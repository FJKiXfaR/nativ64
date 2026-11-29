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

use spirv::{Capability, Decoration, GlslStd450Op as GL, Op, StorageClass};

use super::{bad, FCmp, Gen, Opd, SpirvError, Tr, R};
use crate::shader::gfx10::{Enc, Operand, Slot};
use crate::shader::io::{Class, StageIo};
use crate::shader::ir::{Func, Inst, Reg, Src, Term, Val, ValDef};
use crate::shader::resource::SamplerDesc;
use crate::shader::spirv::alu::{Backend, Ctx, Unsupported};
use crate::shader::spirv::builder::inst;

/// A buffer format's numeric convention (the last word of its `BUF_FMT_` name).
#[derive(Clone, Copy, PartialEq, Eq)]
enum BufNum {
    Unorm,
    Snorm,
    Uint,
    Sint,
    Float,
}

/// The typed buffer formats a runtime-format load converts, most used first: the DXGI format,
/// the components' bit widths and their numeric convention (16-bit floats as half).
const KNOWN_FORMATS: &[(u32, &[u32], BufNum)] = &[
    (41, &[32], BufNum::Float),
    (39, &[32], BufNum::Float),
    (42, &[32], BufNum::Uint),
    (43, &[32], BufNum::Sint),
    (57, &[16], BufNum::Uint),
    (62, &[8], BufNum::Uint),
    (2, &[32, 32, 32, 32], BufNum::Float),
    (17, &[32, 32], BufNum::Uint),
    (10, &[16, 16, 16, 16], BufNum::Float),
    (12, &[16, 16, 16, 16], BufNum::Uint),
    (36, &[16, 16], BufNum::Uint),
    (50, &[8, 8], BufNum::Uint),
    (61, &[8], BufNum::Unorm),
    (54, &[16], BufNum::Float),
    (27, &[8, 8, 8, 8], BufNum::Unorm),
    (28, &[8, 8, 8, 8], BufNum::Unorm),
    (11, &[16, 16, 16, 16], BufNum::Unorm),
    (35, &[16, 16], BufNum::Unorm),
    (49, &[8, 8], BufNum::Unorm),
    (56, &[16], BufNum::Unorm),
    // R10G10B10A2
    (24, &[10, 10, 10, 2], BufNum::Unorm),
    (25, &[10, 10, 10, 2], BufNum::Uint),
];

/// The formats a runtime-format load converts, keyed by what the descriptor carries: a loaded
/// view record names a DXGI format, a V# the code built names a GFX10 data format.
fn format_table(gfx: bool) -> &'static [(u32, Vec<u32>, BufNum)] {
    static DXGI: std::sync::OnceLock<Vec<(u32, Vec<u32>, BufNum)>> = std::sync::OnceLock::new();
    static GFX: std::sync::OnceLock<Vec<(u32, Vec<u32>, BufNum)>> = std::sync::OnceLock::new();
    let table = if gfx { &GFX } else { &DXGI };
    table.get_or_init(|| {
        if gfx {
            // every format the ISA table names, keyed by its data-format code
            (0..=127u32)
                .filter_map(|code| {
                    let (bits, num) = ufmt(code as u8).ok()?;
                    Some((code, bits, num))
                })
                .collect()
        } else {
            KNOWN_FORMATS
                .iter()
                .map(|&(dxgi, bits, num)| (dxgi, bits.to_vec(), num))
                .collect()
        }
    })
}

/// Components (bits each) and the numeric convention of an MTBUF format byte.
fn ufmt(f: u8) -> R<(Vec<u32>, BufNum)> {
    let name = crate::shader::gfx10::table_ext::UFMT
        .get(usize::from(f))
        .copied()
        .unwrap_or("");
    let name = name.strip_prefix("BUF_FMT_").unwrap_or("");
    if name.is_empty() {
        // the table leaves the default format (8_UNORM) unnamed
        if f == 1 {
            return Ok((vec![8], BufNum::Unorm));
        }
        return refuse(&format!("buffer format {f}"));
    }
    let mut parts: Vec<&str> = name.split('_').collect();
    let num = match parts.pop().unwrap_or("") {
        "UNORM" => BufNum::Unorm,
        "SNORM" => BufNum::Snorm,
        "UINT" => BufNum::Uint,
        "SINT" => BufNum::Sint,
        "FLOAT" => BufNum::Float,
        other => return refuse(&format!("buffer format {name} ({other})")),
    };
    let mut bits = Vec::new();
    for p in parts {
        bits.push(match p {
            "2" => 2,
            "8" => 8,
            "10" => 10,
            "16" => 16,
            "32" => 32,
            other => return refuse(&format!("buffer format {name} ({other})")),
        });
    }
    if bits.is_empty() {
        return refuse(&format!("buffer format {name}"));
    }
    Ok((bits, num))
}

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
    /// The loaded descriptor dwords the program uses as plain numbers (to build another
    /// descriptor out of them, say): the load emits that descriptor's V# words for them.
    numbers: HashSet<Val>,
    /// Every value that holds a dword of a loaded descriptor (the loads' results, and copies
    /// and phis of them).
    loaded: HashSet<Val>,
    /// `loaded` plus the dwords staged through the VGPR file (`v_writelane_b32` and back): a
    /// typed-buffer load's format is one of those, but the phi rule must not treat them as
    /// table words.
    format_ok: HashSet<Val>,
    /// A raw scalar load or a built buffer has a base that does not trace to user data: an
    /// address the program read from memory or computed from it, which the backend cannot
    /// translate (`Translated::memory_addresses`).
    memory_addresses: bool,
    /// The SMEM loads that read the program's own code (a literal table at `s_getpc` plus a
    /// computed offset): they are served from the code words the module embeds.
    pub(super) code_loads: HashSet<(usize, usize)>,
    /// The code bytes those loads reach (a window of the code, so a program's whole code is
    /// not embedded): its first byte.
    pub(super) code_window: u32,
}

/// Whether `s` is computed from user data and constants only (scalar arithmetic, copies and
/// phis of such): a root descriptor's address, or a flag word of a buffer the code builds.
fn user_derived(f: &Func, s: Src, depth: u32) -> bool {
    let Src::Val(v) = s else {
        return matches!(s, Src::Const(_));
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

/// Whether the program reads memory through an address that is not user data: a raw scalar
/// load, or a buffer the code builds (not loaded from a table), whose words are not
/// user-derived.
fn reads_memory_addresses(
    f: &Func,
    loaded: &HashSet<Val>,
    table_loads: &HashMap<(usize, usize), u16>,
) -> bool {
    let is_loaded = |s: &Src| matches!(s, Src::Val(v) if loaded.contains(v));
    for (b, blk) in f.blocks.iter().enumerate() {
        for (k, i) in blk.insts.iter().enumerate() {
            let name = i.instr.name();
            let words: Option<&[Src]> = match i.instr.enc {
                Enc::Smem if name.starts_with("s_load_dword") => {
                    if table_loads.contains_key(&(b, k)) {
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
                continue;
            }
            if !w.iter().all(|s| user_derived(f, *s, 0)) {
                return true;
            }
        }
    }
    false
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
    // `v_readlane_b32`/`v_readfirstlane_b32` broadcast a descriptor dword a lane holds (a
    // program that picks a descriptor by lane, say), so the result is that loaded dword
    matches!(
        i.instr.name(),
        "s_mov_b32" | "s_mov_b64" | "v_readlane_b32" | "v_readfirstlane_b32"
    )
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
) -> Result<Analysis, SpirvError> {
    let mut a = Analysis {
        table_loads: HashMap::new(),
        origin: HashMap::new(),
        loaded: HashSet::new(),
        format_ok: HashSet::new(),
        numbers: HashSet::new(),
        memory_addresses: false,
        code_loads: HashSet::new(),
        code_window: 0,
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
                // the low dword still names the table and the translation of the slot uses the
                // low dword only; a high dword the analysis cannot see through is accepted
                // rather than refusing the program (it is logged once)
                crate::backend::vk::log_once(
                    "a table address with a high dword: the low dword names the table".into(),
                );
            }
            a.table_loads.insert((b, k), n);
            a.loaded.extend(i.dsts.iter().map(|d| d.1));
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
        a.memory_addresses = reads_memory_addresses(f, &a.loaded, &a.table_loads);
        return Ok(a);
    }
    // copies and phis of loaded dwords are loaded dwords
    loop {
        let before = (a.loaded.len(), a.origin.len());
        for blk in &f.blocks {
            for p in &blk.phis {
                if !p.args.is_empty()
                    && p.args
                        .iter()
                        .all(|(_, s)| matches!(s, Src::Val(v) if a.loaded.contains(v)))
                {
                    a.loaded.insert(p.dst);
                    let mut from = p.args.iter().filter_map(|(_, s)| match s {
                        Src::Val(v) if *v != p.dst => Some(a.origin.get(v).copied()),
                        _ => None,
                    });
                    if let Some(Some(o)) = from.next() {
                        if from.all(|x| x == Some(o)) {
                            a.origin.insert(p.dst, o);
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
                            if let Some(&o) = a.origin.get(v) {
                                a.origin.insert(*val, o);
                            }
                        }
                    }
                }
            }
        }
        if (a.loaded.len(), a.origin.len()) == before {
            break;
        }
    }
    // the format word of a typed-buffer load can be staged through lanes: follow the register
    // file for the format check only (the descriptor and phi rules stay on `loaded`)
    a.format_ok = a.loaded.clone();
    loop {
        let before = a.format_ok.len();
        for blk in &f.blocks {
            for i in blk.insts.iter().filter(|i| {
                matches!(
                    i.instr.name(),
                    "s_mov_b32"
                        | "s_mov_b64"
                        | "v_readlane_b32"
                        | "v_readfirstlane_b32"
                        | "v_writelane_b32"
                )
            }) {
                for (j, (_, val)) in i.dsts.iter().enumerate() {
                    let from = i.srcs.first().and_then(|s| s.get(j));
                    if matches!(from, Some(Src::Val(v)) if a.format_ok.contains(v)) {
                        a.format_ok.insert(*val);
                    }
                }
            }
        }
        if a.format_ok.len() == before {
            break;
        }
    }
    let is_loaded = |s: &Src| matches!(s, Src::Val(v) if a.loaded.contains(v));
    // the loaded dwords some instruction uses as a plain number: the load emits the console
    // V# words of the descriptor's view for them (a program builds a new descriptor out of
    // them, say)
    let mut numbers: HashSet<Val> = HashSet::new();
    // phi destinations that mixed a descriptor word with other values: plain numbers
    let mut number_phis: HashSet<Val> = HashSet::new();
    for blk in &f.blocks {
        for i in blk.insts.iter().filter(|i| !is_copy(i)) {
            let n = i.srcs.len();
            for (j, s) in i.srcs.iter().enumerate() {
                if descriptor_operand(i, j, n) {
                    continue;
                }
                for x in s {
                    if let Src::Val(v) = x {
                        if a.loaded.contains(v) {
                            numbers.insert(*v);
                        }
                    }
                }
            }
        }
    }
    // a phi may carry such numbers (the words of two descriptors, say), but not a descriptor
    // a descriptor operand still resolves by its slot. A phi nothing reads cannot be one: the
    // title's programs keep dead phis of half-built descriptors.
    let numeric = |s: &Src| matches!(s, Src::Val(v) if numbers.contains(v));
    // the values that reach a descriptor operand: a phi of loaded words is only refused when
    // it (or a phi it feeds) is used as a descriptor
    let mut descriptors: HashSet<Val> = HashSet::new();
    for blk in &f.blocks {
        for i in &blk.insts {
            let n = i.srcs.len();
            for (j, s) in i.srcs.iter().enumerate() {
                if descriptor_operand(i, j, n) {
                    for x in s {
                        if let Src::Val(v) = x {
                            descriptors.insert(*v);
                        }
                    }
                }
            }
        }
    }
    loop {
        let before = descriptors.len();
        for blk in &f.blocks {
            for p in &blk.phis {
                if descriptors.contains(&p.dst) {
                    for (_, s) in &p.args {
                        if let Src::Val(v) = s {
                            descriptors.insert(*v);
                        }
                    }
                }
            }
        }
        if descriptors.len() == before {
            break;
        }
    }
    let mut used: HashSet<Val> = HashSet::new();
    for blk in &f.blocks {
        for i in &blk.insts {
            for s in i.srcs.iter().flatten() {
                if let Src::Val(v) = s {
                    used.insert(*v);
                }
            }
        }
        for p in &blk.phis {
            for (_, s) in &p.args {
                if let Src::Val(v) = s {
                    used.insert(*v);
                }
            }
        }
        if let Term::Branch { cond, .. } = &blk.term {
            for (_, s) in cond {
                if let Src::Val(v) = s {
                    used.insert(*v);
                }
            }
        }
    }
    let mut unload: HashSet<Val> = HashSet::new();
    for blk in &f.blocks {
        for p in &blk.phis {
            if a.loaded.contains(&p.dst) || !used.contains(&p.dst) || !descriptors.contains(&p.dst)
            {
                continue;
            }
            let sources = |f: &dyn Fn(&Src) -> bool| p.args.iter().any(|(_, s)| f(s));
            // only a word loaded from a descriptor table at a constant offset makes the phi a
            // descriptor half: a dword copied through the register file (the readlane staging)
            // is a plain value, as it was before those copies were followed
            let table_word = |s: &Src| matches!(s, Src::Val(v) if a.origin.contains_key(v));
            if sources(&table_word) && !p.args.iter().all(|(_, s)| numeric(s) || !table_word(s)) {
                // the phi mixes a descriptor word with other values: keep it a plain number, so
                // it is not mistaken for a table slot; a descriptor built from it reads through
                // the import guard and stays inside the device
                number_phis.insert(p.dst);
                unload.insert(p.dst);
            }
        }
        if let Term::Branch { cond, .. } = &blk.term {
            if cond.iter().any(|(_, s)| is_loaded(s)) {
                return refuse("a loaded descriptor's words in a branch condition");
            }
        }
    }
    for v in unload {
        a.loaded.remove(&v);
    }
    numbers.extend(number_phis);
    a.numbers = numbers;
    // the program's own address (`s_getpc_b64`): values computed from it point into the code
    let mut code_vals: HashSet<Val> = HashSet::new();
    let mut code_window = u32::MAX;
    loop {
        let before = code_vals.len();
        for blk in &f.blocks {
            for i in &blk.insts {
                for s in i.srcs.iter().flatten() {
                    if let Src::CodeLo(o) = s {
                        code_window = code_window.min(o & !15);
                    }
                }
                let from_code = i.srcs.iter().flatten().any(|s| {
                    matches!(s, Src::CodeLo(_) | Src::CodeHi)
                        || matches!(s, Src::Val(v) if code_vals.contains(v))
                });
                if from_code {
                    for (_, v) in &i.dsts {
                        code_vals.insert(*v);
                    }
                }
            }
        }
        if code_vals.len() == before {
            break;
        }
    }
    for (b, blk) in f.blocks.iter().enumerate() {
        for (k, i) in blk.insts.iter().enumerate() {
            if i.instr.enc != Enc::Smem || !i.instr.name().starts_with("s_load_dword") {
                continue;
            }
            let code = i.srcs.first().is_some_and(|s| {
                s.iter()
                    .any(|x| matches!(x, Src::Val(v) if code_vals.contains(v)))
            });
            if code {
                a.code_loads.insert((b, k));
            }
        }
    }
    if code_window != u32::MAX {
        a.code_window = code_window;
    }
    a.memory_addresses = reads_memory_addresses(f, &a.loaded, &a.table_loads);
    Ok(a)
}

// ---------------------------------------------------------------------------------------
// Emission state

/// The resource variables of the entry point, created on first use.
pub(in crate::shader::spirv) struct Res {
    pub(super) analysis: Analysis,
    /// The root block pointer, computed in the entry block.
    pub(super) root: Option<u32>,
    /// Sampled-image arrays by image dimension: `(variable, image type)`.
    textures: BTreeMap<u8, (u32, u32)>,
    sampler_array: Option<u32>,
    /// Storage-image arrays by image dimension: `(variable, image type)` (set 0, binding 1).
    images: BTreeMap<u8, (u32, u32)>,
    /// The same, with a typed format for `OpImageTexelPointer` (set 0, binding 5).
    atomic_images: BTreeMap<u8, (u32, u32)>,
    /// The workgroup memory (compute) and its size in dwords.
    lds: Option<u32>,
    /// Static samplers: set 1, binding k = `samplers[k]`.
    pub(super) samplers: Vec<SamplerDesc>,
    /// The import table variable and its struct type (set 0, binding 3).
    imports: Option<(u32, u32)>,
    /// The loop clamp's counter (set 0, binding 4).
    pub(super) clamp_log: Option<u32>,
    /// The ids already decorated NonUniform.
    non_uniform: HashSet<u32>,
    static_vars: Vec<u32>,
    /// A `Function` variable the guarded loads write their result to.
    tmp: Option<u32>,
    /// The import table's device range, loaded from the root block once.
    pub(super) mem_range: Option<(u32, u32)>,
}

impl Res {
    /// Whether the entry reads a texture or a sampler of the bindless set, and whether it reads
    /// memory through an address that is not user data.
    pub(in crate::shader::spirv) fn flags(&self) -> (bool, bool, bool) {
        (
            !self.textures.is_empty()
                || !self.images.is_empty()
                || self.sampler_array.is_some()
                || !self.samplers.is_empty(),
            self.analysis.memory_addresses,
            !self.images.is_empty(),
        )
    }

    pub(super) fn new(analysis: Analysis) -> Self {
        Self {
            mem_range: None,
            analysis,
            root: None,
            textures: BTreeMap::new(),
            sampler_array: None,
            images: BTreeMap::new(),
            atomic_images: BTreeMap::new(),
            lds: None,
            samplers: Vec::new(),
            imports: None,
            clamp_log: None,
            non_uniform: HashSet::new(),
            static_vars: Vec::new(),
            tmp: None,
        }
    }
}

/// A buffer: base address and size in bytes (both 64-bit), stride (32-bit).
struct Buf {
    base: u32,
    size: u32,
    stride: u32,
}

/// Workgroup-memory dwords a program that uses LDS without declaring any gets.
const MIN_LDS: u32 = 256;

/// `(set, binding)` of the bindless arrays (`docs/shaders.md`, Resources).
const SET_BINDLESS: u32 = 0;
const BIND_SAMPLED: u32 = 0;
const BIND_STORAGE: u32 = 1;
/// The storage images again with a typed format, for `OpImageTexelPointer`.
const BIND_ATOMIC: u32 = 5;
const BIND_SAMPLERS: u32 = 2;
/// The set of the static samplers.
const SET_STATIC: u32 = 1;

impl<'a> Tr<'a> {
    pub(super) fn res(&mut self) -> &mut Res {
        &mut self.st().res
    }

    fn t64(&mut self) -> u32 {
        self.g.m.capability(Capability::Int64);
        self.g.m.global(Op::TypeInt, None, &[64, 0])
    }

    fn k64(&mut self, v: u64) -> u32 {
        let t = self.t64();
        self.g
            .m
            .global(Op::Constant, Some(t), &[v as u32, (v >> 32) as u32])
    }

    fn zext(&mut self, x: u32) -> u32 {
        let t = self.t64();
        self.g.op(Op::UConvert, t, &[x])
    }

    fn add64(&mut self, a: u32, b: u32) -> u32 {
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

    /// An atomic on the dword at a device address: its value before the operation. A float
    /// atomic (min/max) names a float pointer and returns a float.
    fn bda_atomic(&mut self, op: Op, addr: u32, v: Option<u32>, float: bool) -> u32 {
        let t = if float {
            self.g.t_f32()
        } else {
            self.g.t_u32()
        };
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, t);
        let ptr = self.g.op(Op::ConvertUToPtr, p, &[addr]);
        // Device scope, relaxed
        let (scope, relaxed) = (self.g.k(1), self.g.k(0));
        match v {
            Some(v) => self.g.op(op, t, &[ptr, scope, relaxed, v]),
            None => self.g.op(op, t, &[ptr, scope, relaxed]),
        }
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

    /// `view_table` (member 2 of the root block).
    /// The device address range every import lies in (`0..0` when nothing is imported): a
    /// buffer the code builds whose base falls outside it was built from a title address that
    /// was never imported, and reading it would fault the device.
    fn mem_range(&mut self) -> (u32, u32) {
        if let Some(r) = self.res().mem_range {
            return r;
        }
        let t = self.t64();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, t);
        let root = self.root();
        let (k3, k4) = (self.g.k(3), self.g.k(4));
        let a = self.g.op(Op::AccessChain, p, &[root, k3]);
        let lo = self.g.op(Op::Load, t, &[a, 2, 8]);
        let a = self.g.op(Op::AccessChain, p, &[root, k4]);
        let hi = self.g.op(Op::Load, t, &[a, 2, 8]);
        self.res().mem_range = Some((lo, hi));
        (lo, hi)
    }

    fn view_table(&mut self) -> u32 {
        let t = self.t64();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, t);
        let root = self.root();
        let two = self.g.k(2);
        let a = self.g.op(Op::AccessChain, p, &[root, two]);
        self.g.op(Op::Load, t, &[a, 2, 8])
    }

    /// The value at `addr` when `valid`, else 0.
    fn guarded_load(&mut self, addr: u32, valid: u32) -> R<u32> {
        let tmp = match self.res().tmp {
            Some(v) => v,
            None => {
                let tu = self.g.t_u32();
                let pf = self.g.t_ptr(StorageClass::Function, tu);
                let v = self.g.m.id();
                self.g
                    .locals
                    .extend(inst(Op::Variable, &[pf, v, StorageClass::Function as u32]));
                self.res().tmp = Some(v);
                v
            }
        };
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

    /// A `u32` at a device address, or 0 when the address is outside the imports (a stale
    /// descriptor index can name one, and an unguarded read would lose the device).
    fn guarded_bda(&mut self, addr: u32) -> R<u32> {
        let (lo, hi) = self.mem_range();
        let tb = self.g.t_bool();
        let above = self.g.op(Op::ULessThanEqual, tb, &[lo, addr]);
        let below = self.g.op(Op::ULessThan, tb, &[addr, hi]);
        let valid = self.g.op(Op::LogicalAnd, tb, &[above, below]);
        self.guarded_load(addr, valid)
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
        let table = self.view_table();
        let i64 = self.zext(index);
        let five = self.g.k(5);
        let off = self.g.op(Op::ShiftLeftLogical, t64, &[i64, five]);
        let rec = self.add64(table, off);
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
        // a null base (a view whose memory is gone) reads nothing instead of faulting at 0
        let is_null = self.g.op(Op::IEqual, tb, &[base, none]);
        let size = self.g.op(Op::Select, t64, &[is_null, none, size]);
        // a stale record can name memory whose import has been freed (the async loading
        // re-imports memory): a base outside the imports reads nothing, like a built one
        let (lo, hi) = self.mem_range();
        let above = self.g.op(Op::ULessThanEqual, tb, &[lo, base]);
        let below = self.g.op(Op::ULessThan, tb, &[base, hi]);
        let valid = self.g.op(Op::LogicalAnd, tb, &[above, below]);
        let size = self.g.op(Op::Select, t64, &[valid, size, none]);
        Buf { base, size, stride }
    }

    /// The dword at byte `off` of the view table record `index` (a runtime value: the record
    /// says what the descriptor names).
    fn record_dword(&mut self, index: u32, off: u64) -> R<u32> {
        let table = self.view_table();
        let i64 = self.zext(index);
        let five = self.g.k(5);
        let t64 = self.t64();
        let sh = self.g.op(Op::ShiftLeftLogical, t64, &[i64, five]);
        let rec = self.add64(table, sh);
        let a = self.add_k64(rec, off);
        // the view table's record is a device read: a stale descriptor index must not fault,
        // so it is bounded by the imports like every other read
        let (lo, hi) = self.mem_range();
        let tb = self.g.t_bool();
        let above = self.g.op(Op::ULessThanEqual, tb, &[lo, a]);
        let below = self.g.op(Op::ULessThan, tb, &[a, hi]);
        let valid = self.g.op(Op::LogicalAnd, tb, &[above, below]);
        self.guarded_load(a, valid)
    }

    /// The dword of `words` that holds the `bits`-wide component starting at byte `bit / 8`.
    fn extract_bits(&mut self, words: &[u32], bit: u32, bits: u32) -> u32 {
        let w = words[(bit / 32) as usize];
        let shift = bit % 32;
        let tu = self.g.t_u32();
        let raw = if shift == 0 {
            w
        } else {
            let sh = self.g.k(shift);
            self.g.op(Op::ShiftRightLogical, tu, &[w, sh])
        };
        let mask = self.g.k(if bits >= 32 {
            u32::MAX
        } else {
            (1u32 << bits) - 1
        });
        self.g.op(Op::BitwiseAnd, tu, &[raw, mask])
    }

    /// A half-float component at bit `bit` of `words` as f32 bits (`UnpackHalf2x16`).
    fn unpack_half(&mut self, words: &[u32], bit: u32) -> u32 {
        let w = words[(bit / 32) as usize];
        let which = (bit % 32) / 16;
        let t2 = self.g.t_v2();
        let v = self.g.ext(t2, GL::UnpackHalf2x16, &[w]);
        let tf = self.g.t_f32();
        let f = self.g.op(Op::CompositeExtract, tf, &[v, which]);
        self.g.as_bits(f)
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
        // a descriptor built from words read out of memory carries a title address, not one of
        // our device addresses: a read through it would fault the device, so a base outside the
        // imports makes the buffer empty (reads return 0)
        let (lo, hi) = self.mem_range();
        let tb = self.g.t_bool();
        let above = self.g.op(Op::ULessThanEqual, tb, &[lo, base]);
        let below = self.g.op(Op::ULessThan, tb, &[base, hi]);
        let valid = self.g.op(Op::LogicalAnd, tb, &[above, below]);
        let zero64 = self.k64(0);
        let size = self.g.op(Op::Select, t64, &[valid, size, zero64]);
        Buf { base, size, stride }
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
        Ok(self.built_buf(w))
    }

    /// Whether the dword at byte `off + 4 * k` of `buf` is inside it.
    fn in_range(&mut self, buf: &Buf, off: u32, k: u64) -> u32 {
        let tb = self.g.t_bool();
        let end = self.add_k64(off, 4 * k + 4);
        self.g.op(Op::ULessThanEqual, tb, &[end, buf.size])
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
        match c.inst.instr.enc {
            Enc::Smem => self.smem(c, b, k),
            Enc::Mubuf | Enc::Mtbuf => self.mubuf(c),
            Enc::Mimg if c.inst.instr.name().starts_with("image_bvh") => self.bvh(c),
            Enc::Mimg if c.inst.instr.name().starts_with("image_load") => self.image_load(c),
            Enc::Mimg if c.inst.instr.name().starts_with("image_store") => self.image_store(c),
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
        if buffer {
            let buf = self.buffer_of(&c.inst.srcs[0], &c.srcs[0])?;
            for j in 0..n {
                let valid = self.in_range(&buf, off, j as u64);
                let a = self.add_k64(buf.base, 4 * j as u64);
                let a = self.add64(a, off);
                out.push(Opd::V(self.guarded_load(a, valid)?));
            }
            return Ok(Some(out));
        }
        if self.res().analysis.code_loads.contains(&(b, k)) {
            // a literal table in the program's own code: the address is a code offset (the
            // module embeds the code words)
            let Some(&lo) = c.srcs.first().and_then(|s| s.first()) else {
                return bad("a code load without its address");
            };
            let lo = self.bits_of(lo);
            let mut out = Vec::new();
            for j in 0..n as u32 {
                let off = if j == 0 {
                    lo
                } else {
                    let k = self.g.k(4 * j);
                    self.g.op(Op::IAdd, tu, &[lo, k])
                };
                let w = self.code_word(off);
                out.push(Opd::V(w));
            }
            return Ok(Some(out));
        }
        if let Some(t) = self.res().analysis.table_loads.get(&(b, k)).copied() {
            // the slot: the table's base plus what the program added to its low dword
            let lo = self.bits_of(c.srcs[0][0]);
            let root = self.root();
            let user = self.user_dword(root, u32::from(t));
            let delta = self.g.op(Op::ISub, tu, &[lo, user]);
            let delta = self.zext(delta);
            let slot = self.table_base(t);
            let slot = self.add64(slot, delta);
            let slot = self.add64(slot, off);
            // our slots hold `"nVEW"` and the registry index; the index is a device read, so
            // it is guarded against the imports (a stale table can name memory that is gone)
            let at = self.add_k64(slot, 4);
            let index = self.guarded_bda(at)?;
            if c.inst
                .dsts
                .iter()
                .any(|d| self.res().analysis.numbers.contains(&d.1))
            {
                // the words are used as numbers (to build another descriptor out of them):
                // the console V# of each view the records describe (a wide load reads the
                // descriptors of consecutive table slots)
                if n % 4 != 0 {
                    return refuse("the words of a descriptor used as numbers, of an odd width");
                }
                let tu = self.g.t_u32();
                for g in 0..(n / 4) as u32 {
                    let slot_g = self.add_k64(slot, u64::from(32 * g));
                    let index_g = if g == 0 {
                        index
                    } else {
                        let at = self.add_k64(slot_g, 4);
                        self.bda_u32(at)
                    };
                    let lo = self.record_dword(index_g, 8)?;
                    let hi = self.record_dword(index_g, 12)?;
                    let stride = self.record_dword(index_g, 20)?;
                    let size = self.record_dword(index_g, 16)?;
                    let mask = self.g.k(0xffff);
                    let hi16 = self.g.op(Op::BitwiseAnd, tu, &[hi, mask]);
                    let sh = self.g.k(16);
                    let st = self.g.op(Op::ShiftLeftLogical, tu, &[stride, sh]);
                    let word1 = self.g.op(Op::BitwiseOr, tu, &[hi16, st]);
                    // the record count: elements for a structured buffer, bytes for a raw one
                    let zero = self.g.k(0);
                    let tb = self.g.t_bool();
                    let raw = self.g.op(Op::IEqual, tb, &[stride, zero]);
                    let count = self.g.op(Op::UDiv, tu, &[size, stride]);
                    let word2 = self.g.select(raw, size, count);
                    out.push(Opd::V(lo));
                    out.push(Opd::V(word1));
                    out.push(Opd::V(word2));
                    out.push(Opd::V(self.g.k(0)));
                }
                return Ok(Some(out));
            }
            out.push(Opd::V(index));
            for _ in 1..n {
                out.push(Opd::V(self.g.k(0)));
            }
            return Ok(Some(out));
        }
        // a raw load from an address the program has: a root descriptor or computed. An
        // address outside the imports is a title address that was never imported (a descriptor
        // word read from memory, say): a load through it would fault the device, so it reads 0.
        let (lo, hi) = (self.bits_of(c.srcs[0][0]), self.bits_of(c.srcs[0][1]));
        let (lo, hi) = (self.zext(lo), self.zext(hi));
        let t64 = self.t64();
        let thirty_two = self.g.k(32);
        let hi = self.g.op(Op::ShiftLeftLogical, t64, &[hi, thirty_two]);
        let base = self.g.op(Op::BitwiseOr, t64, &[lo, hi]);
        let base = self.add64(base, off);
        let (mlo, mhi) = self.mem_range();
        let tb = self.g.t_bool();
        for j in 0..n {
            let a = self.add_k64(base, 4 * j as u64);
            let above = self.g.op(Op::ULessThanEqual, tb, &[mlo, a]);
            let below = self.g.op(Op::ULessThan, tb, &[a, mhi]);
            let valid = self.g.op(Op::LogicalAnd, tb, &[above, below]);
            out.push(Opd::V(self.guarded_load(a, valid)?));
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

    fn mubuf(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let (load, n) = match name {
            "buffer_load_dword" => (true, 1),
            "buffer_load_dwordx2" => (true, 2),
            "buffer_load_dwordx3" => (true, 3),
            "buffer_load_dwordx4" => (true, 4),
            "buffer_store_dword" => (false, 1),
            "buffer_store_dwordx2" => (false, 2),
            "buffer_store_dwordx3" => (false, 3),
            "buffer_store_dwordx4" => (false, 4),
            "buffer_load_ubyte" | "buffer_load_sbyte" | "buffer_load_ushort"
            | "buffer_load_sshort" => (true, 1),
            "buffer_store_short" | "buffer_store_byte" => (false, 1),
            _ => {
                if let Some(op) = name.strip_prefix("buffer_atomic_") {
                    return self.mubuf_atomic(c, op);
                }
                if let Some((load, rest)) = name
                    .strip_prefix("buffer_load_format_")
                    .map(|r| (true, r))
                    .or_else(|| {
                        name.strip_prefix("buffer_store_format_")
                            .map(|r| (false, r))
                    })
                {
                    let (n, half) = Self::format_components(rest)?;
                    return self.mubuf_format(c, load, n, false, half);
                }
                // a typed buffer load (`tbuffer_*`) carries its format in the instruction and
                // always uses its address VGPR
                if let Some((load, rest)) = name
                    .strip_prefix("tbuffer_load_format_")
                    .map(|r| (true, r))
                    .or_else(|| {
                        name.strip_prefix("tbuffer_store_format_")
                            .map(|r| (false, r))
                    })
                {
                    let (n, half) = Self::format_components(rest)?;
                    return self.mubuf_format(c, load, n, true, half);
                }
                return Ok(None);
            }
        };
        let m = i.mem;
        if m.tfe {
            return refuse(&format!("{name} with tfe"));
        }
        let ns = c.srcs.len();
        if ns < 2 || (load && c.inst.dsts.len() != n) {
            return bad("a buffer instruction whose operands do not match its width");
        }
        let buf = self.buffer_of(&c.inst.srcs[ns - 2], &c.srcs[ns - 2])?;
        if std::env::var_os("NATIV64_ORIGINS").is_some() {
            eprintln!(
                "origin: {name} idxen {} offen {} offset {}",
                m.idxen, m.offen, m.offset
            );
        }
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
        let mut out = Vec::new();
        for j in 0..n {
            let valid = self.in_range(&buf, off, j as u64);
            let a = self.add_k64(base, 4 * j as u64);
            if load {
                let ok = self.and(valid, c.active);
                let v = self.guarded_load(a, ok)?;
                // a byte or a word of the view: its low bits, extended
                let v = match name {
                    "buffer_load_ubyte" => self.narrow(v, 8, false),
                    "buffer_load_sbyte" => self.narrow(v, 8, true),
                    "buffer_load_ushort" => self.narrow(v, 16, false),
                    "buffer_load_sshort" => self.narrow(v, 16, true),
                    _ => v,
                };
                out.push(self.lane_result(c, j, v));
            } else {
                let Some(&d) = c.srcs[0].get(j) else {
                    return bad("a buffer store with too few data dwords");
                };
                let d = self.bits_of(d);
                let ok = self.and(valid, c.active);
                match name {
                    "buffer_store_short" | "buffer_store_byte" => {
                        // the 16-bit (or 8-bit) field of the dword the address names
                        let (bits, at_mask) = if name == "buffer_store_short" {
                            (16u32, 2u32)
                        } else {
                            (8u32, 3u32)
                        };
                        let old = self.guarded_load(a, ok)?;
                        let tu = self.g.t_u32();
                        let tb = self.g.t_bool();
                        // the address is 64-bit: the byte offset within the dword is its low half
                        let a_lo = self.g.op(Op::UConvert, tu, &[a]);
                        let mask_k = self.g.k(at_mask);
                        let at = self.g.op(Op::BitwiseAnd, tu, &[a_lo, mask_k]);
                        let three = self.g.k(3);
                        let sh = self.g.op(Op::ShiftLeftLogical, tu, &[at, three]);
                        let field = self.g.k((1u32 << bits) - 1);
                        let value = self.g.op(Op::BitwiseAnd, tu, &[d, field]);
                        let value = self.g.op(Op::ShiftLeftLogical, tu, &[value, sh]);
                        let keep = self.g.op(Op::ShiftLeftLogical, tu, &[field, sh]);
                        let keep = self.g.op(Op::Not, tu, &[keep]);
                        let kept = self.g.op(Op::BitwiseAnd, tu, &[old, keep]);
                        let new = self.g.op(Op::BitwiseOr, tu, &[kept, value]);
                        let _ = tb;
                        self.guarded(Some(ok), |t| {
                            t.bda_store_u32(a, new);
                            Ok(())
                        })?;
                    }
                    _ => {
                        self.guarded(Some(ok), |t| {
                            t.bda_store_u32(a, d);
                            Ok(())
                        })?;
                    }
                }
            }
        }
        Ok(Some(out))
    }

    /// `buffer_atomic_*`: a 32-bit atomic on the buffer at the address. Device scope,
    /// relaxed ordering; the old value is written back only with `glc` (an atomic's
    /// destination is otherwise not a result).
    fn mubuf_atomic(&mut self, c: &Ctx<Gen>, op: &str) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let m = i.mem;
        let (spirv_op, operands) = match op {
            "add" => (Op::AtomicIAdd, 1),
            "sub" => (Op::AtomicISub, 1),
            "smin" => (Op::AtomicSMin, 1),
            "umin" => (Op::AtomicUMin, 1),
            "smax" => (Op::AtomicSMax, 1),
            "umax" => (Op::AtomicUMax, 1),
            "and" => (Op::AtomicAnd, 1),
            "or" => (Op::AtomicOr, 1),
            "xor" => (Op::AtomicXor, 1),
            "exchange" | "swap" => (Op::AtomicExchange, 1),
            "inc" => (Op::AtomicIIncrement, 0),
            "dec" => (Op::AtomicIDecrement, 0),
            "cmpswap" => (Op::AtomicCompareExchange, 2),
            _ => return refuse(&format!("buffer_atomic_{op}")),
        };
        let ns = c.srcs.len();
        if ns < 2 {
            return bad("a buffer atomic without a descriptor");
        }
        let buf = self.buffer_of(&c.inst.srcs[ns - 2], &c.srcs[ns - 2])?;
        let tu = self.g.t_u32();
        let t64 = self.t64();
        let soff = self.bits_of(c.srcs[ns - 1][0]);
        let mut off = self.zext(soff);
        off = self.add_k64(off, u64::from(m.offset as u32));
        let mut at = c
            .srcs
            .get(1)
            .filter(|_| m.offen || m.idxen)
            .map(|v| v.iter());
        if m.idxen {
            let Some(&ix) = at.as_mut().and_then(|a| a.next()) else {
                return bad("a buffer index operand is missing");
            };
            let ix = self.bits_of(ix);
            let ix = self.zext(ix);
            let stride = self.zext(buf.stride);
            let step = self.g.op(Op::IMul, t64, &[ix, stride]);
            off = self.add64(off, step);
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
        let inside = self.in_range(&buf, off, 0);
        let ok = self.and(inside, c.active);
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, tu);
        let ptr = self.g.op(Op::ConvertUToPtr, p, &[base]);
        let scope = self.g.k(1);
        let relaxed = self.g.k(0);
        let value = if operands >= 1 {
            Some(self.bits_of(c.srcs[0][0]))
        } else {
            None
        };
        let old = match spirv_op {
            Op::AtomicCompareExchange => {
                let cmp = value.unwrap_or(0);
                let new = self.bits_of(c.srcs[0][1]);
                self.g
                    .op(spirv_op, tu, &[ptr, scope, relaxed, relaxed, cmp, new])
            }
            Op::AtomicIIncrement | Op::AtomicIDecrement => {
                self.g.op(spirv_op, tu, &[ptr, scope, relaxed])
            }
            _ => {
                let Some(v) = value else {
                    return bad("a buffer atomic without a value");
                };
                self.g.op(spirv_op, tu, &[ptr, scope, relaxed, v])
            }
        };
        if c.inst.dsts.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let zero = self.g.k(0);
        let picked = self.g.select(ok, old, zero);
        Ok(Some(vec![self.lane_result(c, 0, picked)]))
    }

    /// The component count of a `*_format_x/y/z/w` opcode suffix.
    fn format_components(suffix: &str) -> R<(usize, bool)> {
        // `d16_*` converts the format's components to halves, two to a dword
        let (suffix, half) = match suffix.strip_prefix("d16_") {
            Some(r) => (r, true),
            None => (suffix, false),
        };
        let n = match suffix {
            "x" => 1,
            "xy" => 2,
            "xyz" => 3,
            "xyzw" => 4,
            other => return refuse(&format!("buffer format op '{other}'")),
        };
        Ok((n, half))
    }

    /// `buffer_load_format_*` / `buffer_store_format_*`: `n` components of the instruction's
    /// buffer format at the address (the descriptor's stride steps between elements).
    fn mubuf_format(
        &mut self,
        c: &Ctx<Gen>,
        load: bool,
        n: usize,
        address_used: bool,
        half: bool,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let m = i.mem;
        // a `buffer_*_format_*` op has no format of its own: the descriptor's (a runtime value
        // in the view record) names it, so the components are only known per candidate format
        let runtime = m.format == 0 && !address_used;
        // where a runtime format comes from: a loaded view's record (a DXGI format) or the
        // descriptor the code built (its own GFX10 data-format field, word 3 bits 12..18)
        let resources = c.srcs.len().saturating_sub(2);
        let runtime_src: Option<(u32, bool)> = if !runtime || c.srcs.len() < 2 {
            None
        } else if matches!(
            c.inst.srcs[resources].first(),
            Some(Src::Val(v)) if self.res().analysis.format_ok.contains(v)
        ) {
            let index = self.bits_of(c.srcs[resources][0]);
            Some((self.record_dword(index, 4)?, false))
        } else if c.srcs[resources].len() >= 4 && std::env::var_os("NATIV64_NO_BUILT_FMT").is_none()
        {
            let w3 = self.bits_of(c.srcs[resources][3]);
            let tu = self.g.t_u32();
            let (k12, mask) = (self.g.k(12), self.g.k(0x7f));
            let code = self.g.op(Op::ShiftRightLogical, tu, &[w3, k12]);
            let code = self.g.op(Op::BitwiseAnd, tu, &[code, mask]);
            Some((code, true))
        } else {
            None
        };
        if runtime && runtime_src.is_none() {
            return refuse(&format!("{} of a descriptor that is not loaded", i.name()));
        }
        let (bits, num) = if runtime {
            (Vec::new(), BufNum::Uint)
        } else {
            ufmt(m.format)?
        };
        if !runtime && bits.len() < n {
            return bad("a buffer format op wider than its format");
        }
        let elem: u32 = if runtime {
            // the widest format the runtime chain reads
            16
        } else {
            // a packed format (2_10_10_10) still covers whole bytes
            bits.iter().sum::<u32>().div_ceil(8)
        };
        // a half result packs two components per dword
        let words = if half { n.div_ceil(2) } else { n };
        let ns = c.srcs.len();
        if ns < 2 || (load && c.inst.dsts.len() != words) {
            return bad("a buffer format op whose operands do not match its width");
        }
        let buf = self.buffer_of(&c.inst.srcs[ns - 2], &c.srcs[ns - 2])?;
        let t64 = self.t64();
        let soff = self.bits_of(c.srcs[ns - 1][0]);
        let mut off = self.zext(soff);
        off = self.add_k64(off, u64::from(m.offset as u32));
        let addr = usize::from(load);
        let mut at = c
            .srcs
            .get(addr)
            .filter(|_| m.offen || m.idxen || address_used)
            .map(|v| v.iter());
        if m.idxen {
            let Some(&ix) = at.as_mut().and_then(|a| a.next()) else {
                return bad("a buffer index operand is missing");
            };
            let ix = self.bits_of(ix);
            let ix = self.zext(ix);
            let stride = self.zext(buf.stride);
            let scaled = self.g.op(Op::IMul, t64, &[ix, stride]);
            // a descriptor with no stride steps by the format's own size
            let tb = self.g.t_bool();
            let zero = self.g.k(0);
            let raw = self.g.op(Op::IEqual, tb, &[buf.stride, zero]);
            let size = self.k64(u64::from(elem));
            let by_format = self.g.op(Op::IMul, t64, &[ix, size]);
            let step = self.g.op(Op::Select, t64, &[raw, by_format, scaled]);
            off = self.add64(off, step);
        }
        // a typed buffer's address is a byte offset when it is not an element index
        if m.offen || (address_used && !m.idxen) {
            let Some(&vo) = at.as_mut().and_then(|a| a.next()) else {
                return bad("a buffer offset operand is missing");
            };
            let vo = self.bits_of(vo);
            let vo = self.zext(vo);
            off = self.add64(off, vo);
        }
        let base = self.add64(buf.base, off);
        let tb = self.g.t_bool();
        let end = self.add_k64(off, u64::from(elem));
        let inside = self.g.op(Op::ULessThanEqual, tb, &[end, buf.size]);
        let tu = self.g.t_u32();
        let dwords = elem.div_ceil(4);
        let runtime_fmt = runtime_src;
        if !load {
            if let Some((fmt, gfx)) = runtime_fmt {
                // one predicated store per candidate format: the bytes a store covers depend
                // on the format, so each candidate writes its own range
                let tb = self.g.t_bool();
                let tu = self.g.t_u32();
                for &(dxgi, ref cbits, cnum) in format_table(gfx) {
                    if cbits.len() < n {
                        continue;
                    }
                    let bytes: u32 = cbits[..n].iter().map(|b| b / 8).sum();
                    let dwords = bytes.div_ceil(4) as usize;
                    let mut words = vec![self.g.k(0); dwords];
                    let mut bit = 0u32;
                    for (j, &b) in cbits.iter().take(n).enumerate() {
                        let d = self.store_data(c, j, half)?;
                        let raw = self.pack_component(d, b, cnum);
                        let shift = bit % 32;
                        let at = (bit / 32) as usize;
                        let raw = if shift == 0 {
                            raw
                        } else {
                            let sh = self.g.k(shift);
                            self.g.op(Op::ShiftLeftLogical, tu, &[raw, sh])
                        };
                        words[at] = self.g.op(Op::BitwiseOr, tu, &[words[at], raw]);
                        bit += b;
                    }
                    let want = self.g.k(dxgi);
                    let is = self.g.op(Op::IEqual, tb, &[fmt, want]);
                    for (k, &w) in words.iter().enumerate() {
                        let kk = k as u32;
                        let a = self.add_k64(base, u64::from(4 * kk));
                        let end = self.add_k64(off, u64::from(4 * (kk + 1)));
                        let in_range = self.g.op(Op::ULessThanEqual, tb, &[end, buf.size]);
                        let ok = self.and(in_range, Some(is));
                        let ok = self.and(ok, c.active);
                        let whole = 4 * (kk + 1) <= bytes;
                        if whole {
                            self.guarded(Some(ok), |t| {
                                t.bda_store_u32(a, w);
                                Ok(())
                            })?;
                        } else {
                            let old = self.guarded_load(a, ok)?;
                            let kept = self.g.k(u32::MAX << (8 * (bytes - 4 * kk)));
                            let old = self.g.op(Op::BitwiseAnd, tu, &[old, kept]);
                            let merged = self.g.op(Op::BitwiseOr, tu, &[old, w]);
                            self.guarded(Some(ok), |t| {
                                t.bda_store_u32(a, merged);
                                Ok(())
                            })?;
                        }
                    }
                }
                return Ok(Some(Vec::new()));
            }
            // pack the components, then write whole dwords (the last one merges with memory
            // when the store does not cover it)
            let mut words = vec![self.g.k(0); dwords as usize];
            let mut bit = 0u32;
            for (j, &b) in bits.iter().take(n).enumerate() {
                let d = self.store_data(c, j, half)?;
                let raw = self.pack_component(d, b, num);
                let shift = bit % 32;
                let at = (bit / 32) as usize;
                let raw = if shift == 0 {
                    raw
                } else {
                    let sh = self.g.k(shift);
                    self.g.op(Op::ShiftLeftLogical, tu, &[raw, sh])
                };
                words[at] = self.g.op(Op::BitwiseOr, tu, &[words[at], raw]);
                bit += b;
            }
            let stored: u32 = bits[..n].iter().sum::<u32>().div_ceil(8);
            for (k, &w) in words.iter().enumerate() {
                let kk = k as u32;
                let a = self.add_k64(base, u64::from(4 * kk));
                let ok = self.and(inside, c.active);
                let whole = 4 * (kk + 1) <= stored;
                if !whole {
                    // merge with the bytes the store does not cover
                    let old = self.guarded_load(a, ok)?;
                    let kept = self.g.k(if stored > 4 * kk {
                        u32::MAX << (8 * (stored - 4 * kk))
                    } else {
                        u32::MAX
                    });
                    let w = self.g.op(Op::BitwiseAnd, tu, &[old, kept]);
                    let w = self.g.op(Op::BitwiseOr, tu, &[w, words[k]]);
                    self.guarded(Some(ok), |t| {
                        t.bda_store_u32(a, w);
                        Ok(())
                    })?;
                } else {
                    self.guarded(Some(ok), |t| {
                        t.bda_store_u32(a, w);
                        Ok(())
                    })?;
                }
            }
            return Ok(Some(Vec::new()));
        }
        let mut words = Vec::new();
        for k in 0..dwords {
            let a = self.add_k64(base, u64::from(4 * k));
            let ok = self.and(inside, c.active);
            words.push(self.guarded_load(a, ok)?);
        }
        let mut out = Vec::new();
        if let Some((fmt, gfx)) = runtime_fmt {
            // one conversion per candidate format, selected by the descriptor's format
            let tb = self.g.t_bool();
            for j in 0..n {
                let mut selected = self.g.k(0);
                for &(dxgi, ref cbits, cnum) in format_table(gfx) {
                    if cbits.len() < n {
                        continue;
                    }
                    let bit: u32 = cbits[..j].iter().sum();
                    let v = if matches!(cnum, BufNum::Float) && cbits[j] == 16 {
                        self.unpack_half(&words, bit)
                    } else {
                        let raw = self.extract_bits(&words, bit, cbits[j]);
                        self.unpack_component(raw, cbits[j], cnum)
                    };
                    let want = self.g.k(dxgi);
                    let is = self.g.op(Op::IEqual, tb, &[fmt, want]);
                    selected = self.g.select(is, v, selected);
                }
                out.push(self.lane_result(c, j, selected));
            }
            if half {
                out = self.half_words(out)?;
            }
            return Ok(Some(out));
        }
        let mut bit = 0u32;
        for (j, &b) in bits.iter().take(n).enumerate() {
            let raw = self.extract_bits(&words, bit, b);
            let v = self.unpack_component(raw, b, num);
            out.push(self.lane_result(c, j, v));
            bit += b;
        }
        if half {
            out = self.half_words(out)?;
        }
        Ok(Some(out))
    }

    /// Pack a d16 load's component dwords two halves per word (a lone component leaves the high
    /// half zero).
    fn half_words(&mut self, out: Vec<Opd<Gen>>) -> R<Vec<Opd<Gen>>> {
        let mut vals = Vec::new();
        for o in out {
            match o {
                Opd::V(v) => vals.push(v),
                Opd::B(_) => return bad("a half component that is a mask"),
            }
        }
        let mut words = Vec::new();
        for pair in vals.chunks(2) {
            let lo = pair[0];
            let hi = match pair.get(1) {
                Some(&h) => h,
                None => self.g.k(0),
            };
            let v = self.g.pack_half2(lo, hi);
            words.push(Opd::V(v));
        }
        Ok(words)
    }

    /// Component `j` of a format store's data: a d16 store packs two halves per dword, so the
    /// half is unpacked to the f32 bits the component conversion takes.
    fn store_data(&mut self, c: &Ctx<Gen>, j: usize, half: bool) -> R<u32> {
        let Some(&d) = c.srcs[0].get(if half { j / 2 } else { j }) else {
            return bad("a buffer store with too few data dwords");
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

    /// The dword a format load leaves for one component (float bits for the normalized and
    /// float formats, the integer itself otherwise).
    fn unpack_component(&mut self, raw: u32, bits: u32, num: BufNum) -> u32 {
        let tf = self.g.t_f32();
        match num {
            BufNum::Uint | BufNum::Float => raw,
            BufNum::Unorm => {
                let f = self.g.op(Op::ConvertUToF, tf, &[raw]);
                let scale = self.g.fconst(1.0 / ((1u64 << bits) - 1) as f32);
                let f = self.g.op(Op::FMul, tf, &[f, scale]);
                self.g.as_bits(f)
            }
            BufNum::Snorm => {
                let s = self.sign_extend(raw, bits);
                let f = self.g.op(Op::ConvertSToF, tf, &[s]);
                let scale = self.g.fconst(1.0 / ((1u64 << (bits - 1)) - 1) as f32);
                let f = self.g.op(Op::FMul, tf, &[f, scale]);
                let one = self.g.fconst(1.0);
                let mone = self.g.fconst(-1.0);
                let hi = self.g.ext(tf, GL::FMin, &[f, one]);
                let lo = self.g.ext(tf, GL::FMax, &[hi, mone]);
                self.g.as_bits(lo)
            }
            BufNum::Sint => self.sign_extend(raw, bits),
        }
    }

    /// The packed bits a format store takes for one component.
    fn pack_component(&mut self, d: u32, bits: u32, num: BufNum) -> u32 {
        let (tu, tf) = (self.g.t_u32(), self.g.t_f32());
        match num {
            BufNum::Uint | BufNum::Float | BufNum::Sint => d,
            BufNum::Unorm => {
                let zero = self.g.fconst(0.0);
                let one = self.g.fconst(1.0);
                let f = self.g.as_f32(d);
                let f = self.g.ext(tf, GL::FMax, &[f, zero]);
                let f = self.g.ext(tf, GL::FMin, &[f, one]);
                let scale = self.g.fconst(((1u64 << bits) - 1) as f32);
                let f = self.g.op(Op::FMul, tf, &[f, scale]);
                let f = self.g.ext(tf, GL::RoundEven, &[f]);
                self.g.op(Op::ConvertFToU, tu, &[f])
            }
            BufNum::Snorm => {
                let mone = self.g.fconst(-1.0);
                let one = self.g.fconst(1.0);
                let f = self.g.as_f32(d);
                let f = self.g.ext(tf, GL::FMax, &[f, mone]);
                let f = self.g.ext(tf, GL::FMin, &[f, one]);
                let scale = self.g.fconst(((1u64 << (bits - 1)) - 1) as f32);
                let f = self.g.op(Op::FMul, tf, &[f, scale]);
                let f = self.g.ext(tf, GL::RoundEven, &[f]);
                let s = self.g.op(Op::ConvertFToS, tu, &[f]);
                let mask = self.g.k(if bits >= 32 {
                    u32::MAX
                } else {
                    (1u32 << bits) - 1
                });
                self.g.op(Op::BitwiseAnd, tu, &[s, mask])
            }
        }
    }

    /// A `bits`-wide signed value as i32.
    fn sign_extend(&mut self, raw: u32, bits: u32) -> u32 {
        let sh = self.g.k(32 - bits);
        let t = self.g.t_u32();
        let l = self.g.op(Op::ShiftLeftLogical, t, &[raw, sh]);
        let ti = self.g.m.global(Op::TypeInt, None, &[32, 1]);
        self.g.op(Op::ShiftRightArithmetic, ti, &[l, sh])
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

    /// The array of samplers (set 0, binding 2).
    fn sampler_array(&mut self) -> u32 {
        if let Some(v) = self.res().sampler_array {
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
        self.g
            .m
            .decorate(var, Decoration::Binding, &[BIND_SAMPLERS]);
        self.g.m.name(var, "samplers");
        self.res().sampler_array = Some(var);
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
        // a value can be the index of more than one access chain; one decoration is enough
        if self.res().non_uniform.insert(id) {
            // the decoration requires the capability, or the module is invalid SPIR-V
            self.g.m.capability(Capability::ShaderNonUniform);
            self.g.m.decorate(id, Decoration::NonUniform, &[]);
        }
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

    /// The sampled image a sample or gather instruction reads: the image of the resource row
    /// (a table slot) with the sampler of the next row (or four constant words).
    fn sampled_image(&mut self, c: &Ctx<Gen>) -> R<u32> {
        let name = c.inst.instr.name();
        let m = c.inst.instr.img;
        let ns = c.srcs.len();
        let rsrc = &c.inst.srcs[ns - 2];
        let loaded = |t: &mut Self, s: Option<&Src>| matches!(s, Some(Src::Val(v)) if t.res().analysis.loaded.contains(v));
        // the image descriptor was built or copied from memory: the resource it names is not
        // one of our table slots, so the sample reads the hole (zero) instead of failing the
        // whole program
        let hole = !loaded(self, rsrc.first());
        if hole {
            crate::backend::vk::log_once(
                "a sampled image that is not loaded from a table reads the hole".into(),
            );
        }
        if std::env::var_os("NATIV64_ORIGINS").is_some() {
            let origin = rsrc.first().and_then(|s| match s {
                Src::Val(v) => self.res().analysis.origin.get(v).copied(),
                _ => None,
            });
            eprintln!("origin: {name} image {origin:?}");
        }
        let (tex, img) = self.texture_array(m.dim);
        let index = if hole {
            self.g.k(0)
        } else {
            self.bits_of(c.srcs[ns - 2][0])
        };
        self.non_uniform(index);
        let image = self.array_element(tex, img, index);
        // the sampler: loaded from a table, or four constant words
        let samp = &c.inst.srcs[ns - 1];
        if std::env::var_os("NATIV64_ORIGINS").is_some() {
            let static_words = matches!(
                &samp[..4],
                [Src::Const(_), Src::Const(_), Src::Const(_), Src::Const(_)]
            );
            if static_words {
                let w: Vec<u32> = samp[..4]
                    .iter()
                    .map(|s| match s {
                        Src::Const(c) => *c,
                        _ => u32::MAX,
                    })
                    .collect();
                eprintln!("origin: {name} sampler static words {w:08x?}");
            } else {
                let origin = samp.first().and_then(|s| match s {
                    Src::Val(v) => self.res().analysis.origin.get(v).copied(),
                    _ => None,
                });
                eprintln!("origin: {name} sampler table {origin:?}");
            }
        }
        let ts = self.t_sampler();
        let sampler = if hole {
            let arr = self.sampler_array();
            let si = self.g.k(0);
            self.array_element(arr, ts, si)
        } else if loaded(self, samp.first()) {
            let arr = self.sampler_array();
            let si = self.bits_of(c.srcs[ns - 1][0]);
            self.non_uniform(si);
            self.array_element(arr, ts, si)
        } else {
            // the four words of a sampler state, when they are the program's constants; a
            // word the program computes keeps a default (the address modes and the compare
            // function are too visible to guess)
            let word = |k: usize, default: u32| -> R<u32> {
                match samp.get(k) {
                    Some(Src::Const(c)) => Ok(*c),
                    // W1: min/max LOD (0..max), W2: bilinear, mip linear, no bias,
                    // W3: transparent black
                    Some(_) => Ok(match k {
                        1 => 0xfff << 12,
                        2 => 1 << 20 | 1 << 22 | 2 << 26,
                        3 => 0,
                        _ => default,
                    }),
                    None => Ok(default),
                }
            };
            if !matches!(samp.first(), Some(Src::Const(_))) {
                // a computed sampler: the address modes are not known here, so the first word
                // keeps wrap (0) and the rest their defaults - approximate, but the program
                // runs and samples instead of refusing the whole shader
                let _ = self.g;
            }
            let w = [word(0, 0)?, word(1, 0)?, word(2, 0)?, word(3, 0)?];
            let var = self.static_sampler(SamplerDesc::from_words(w));
            self.g.load(ts, var)
        };
        let tsi = self.g.m.global(Op::TypeSampledImage, None, &[img]);
        let si = self.g.op(Op::SampledImage, tsi, &[image, sampler]);
        self.non_uniform(si);
        Ok(si)
    }

    /// `image_get_resinfo`: width, height, depth or layers and the level count of the level
    /// the address names (a channel the dmask leaves out reads 1).
    fn image_resinfo(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let m = i.img;
        let Some((dim, _arrayed, _ncoord)) = Self::image_dim(m.dim) else {
            return refuse(&format!("image_get_resinfo on dimension {}", m.dim));
        };
        let ns = c.srcs.len();
        if ns < 2 {
            return bad("image_get_resinfo without its operands");
        }
        let addr = &c.srcs[ns - 2];
        if addr.is_empty() {
            return bad("image_get_resinfo without its level");
        }
        let rsrc = &c.inst.srcs[ns - 1];
        let loaded = |t: &mut Self, s: Option<&Src>| matches!(s, Some(Src::Val(v)) if t.res().analysis.loaded.contains(v));
        let hole = !loaded(self, rsrc.first());
        if hole {
            crate::backend::vk::log_once(
                "image_get_resinfo of an image that is not loaded from a table: the hole".into(),
            );
        }
        let (tex, img) = self.texture_array(m.dim);
        let index = if hole {
            self.g.k(0)
        } else {
            self.bits_of(c.srcs[ns - 1][0])
        };
        self.non_uniform(index);
        let image = self.array_element(tex, img, index);
        let mip = self.bits_of(addr[0]);
        self.g.m.capability(Capability::ImageQuery);
        let tu = self.g.t_u32();
        let ncomp = if dim == 1 { 2 } else { 3 };
        let size_ty = self.g.m.global(Op::TypeVector, None, &[tu, ncomp]);
        let size = self.g.op(Op::ImageQuerySizeLod, size_ty, &[image, mip]);
        let levels = self.g.op(Op::ImageQueryLevels, tu, &[image]);
        let one = self.g.k(1);
        let chans: Vec<u32> = (0..4).filter(|ch| m.dmask >> ch & 1 != 0).collect();
        if chans.len() != c.inst.dsts.len() {
            return bad("image_get_resinfo whose results do not match its dmask");
        }
        let mut out = Vec::new();
        for (j, ch) in chans.into_iter().enumerate() {
            let v = match ch {
                0 | 1 => self.g.op(Op::CompositeExtract, tu, &[size, ch]),
                2 if ncomp == 3 => self.g.op(Op::CompositeExtract, tu, &[size, 2]),
                2 => one,
                _ => levels,
            };
            out.push(self.lane_result(c, j, v));
        }
        Ok(Some(out))
    }

    /// `image_gather4_lz`: four texels at LOD 0 of the channel a dmask bit selects (four dwords
    /// per channel) with `OpImageGather`.
    fn image_gather(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let m = i.img;
        // the `_o` forms carry a constant texel offset in the address's last dword
        let (base, offset) = match name.strip_suffix("_o") {
            Some(b) => (b, true),
            None => (name, false),
        };
        let explicit = match base {
            "image_gather4_lz" => false,
            "image_gather4_l" => true,
            _ => return refuse(name),
        };
        if m.d16 || m.tfe || m.lwe || m.unorm {
            return refuse(&format!("{name} with d16, tfe, lwe or unorm"));
        }
        let Some((dim, _arrayed, ncoord)) = Self::image_dim(m.dim) else {
            return refuse(&format!("{name} on dimension {}", m.dim));
        };
        if dim != 1 {
            return refuse(&format!("{name} on a non-2D image"));
        }
        let pixel = matches!(self.io(), StageIo::Pixel(_));
        let ns = c.srcs.len();
        if ns < 3 || c.srcs[ns - 2].len() < 8 || c.srcs[ns - 1].len() < 4 {
            return bad("a gather whose operands do not match its form");
        }
        let addr = &c.srcs[ns - 3];
        let ncoord_words = if m.a16 {
            (ncoord as usize).div_ceil(2)
        } else {
            ncoord as usize
        };
        if addr.len() != ncoord_words + usize::from(explicit) + usize::from(offset) {
            return refuse(&format!("{name} with an address of {} dwords", addr.len()));
        }
        // the explicit form's level is the next address dword
        let mut at = ncoord_words;
        let lod = explicit.then(|| {
            let bits = self.bits_of(addr[at]);
            at += 1;
            self.g.as_f32(bits)
        });
        // a 2D constant offset packs its two signed 16-bit values in one dword
        let off = offset.then(|| {
            let bits = self.bits_of(addr[at]);
            let tu = self.g.t_u32();
            let sign = |t: &mut Self, bits: u32, sh: u32| {
                let s = t.g.k(sh);
                let v = t.g.op(Op::ShiftRightLogical, tu, &[bits, s]);
                let m = t.g.k(0xffff);
                t.g.op(Op::BitwiseAnd, tu, &[v, m])
            };
            let x = sign(self, bits, 0);
            let y = sign(self, bits, 16);
            [self.sign_extend(x, 16), self.sign_extend(y, 16)]
        });
        let chans: Vec<u32> = (0..4).filter(|ch| m.dmask >> ch & 1 != 0).collect();
        if chans.is_empty() {
            return bad("a gather without a channel");
        }
        if c.inst.dsts.len() != 4 * chans.len() {
            return bad("a gather whose results do not match its dmask");
        }
        let si = self.sampled_image(c)?;
        // the coordinates are floats (the console keeps them as dwords)
        let tf = self.g.t_f32();
        let mut cs = Vec::new();
        for k in 0..ncoord as usize {
            let bits = self.bits_of(addr[if m.a16 { k / 2 } else { k }]);
            if m.a16 {
                // two 16-bit half coordinates per dword
                let tu = self.g.t_u32();
                let sh = self.g.k(16 * (k as u32 % 2));
                let x = self.g.op(Op::ShiftRightLogical, tu, &[bits, sh]);
                let half = self.g.k(0xffff);
                let x = self.g.op(Op::BitwiseAnd, tu, &[x, half]);
                let f = self.g.unpack_half(x);
                cs.push(self.g.as_f32(f));
            } else {
                cs.push(self.g.as_f32(bits));
            }
        }
        let coord = if cs.len() == 1 {
            cs[0]
        } else {
            let tv = self
                .g
                .m
                .global(Op::TypeVector, None, &[tf, cs.len() as u32]);
            self.g.op(Op::CompositeConstruct, tv, &cs)
        };
        if !pixel {
            // A program without quad derivatives (a compute or vertex one) cannot gather at an
            // implicit level: the four texels of the 2x2 block at the level are fetched instead.
            return self.gather_fetched(c, chans, &coord, m.dim, lod, off);
        }
        let v4 = self.vec4(Class::Float);
        let tf = self.g.t_f32();
        let tu = self.g.t_u32();
        let mut out = Vec::new();
        for (j, ch) in chans.into_iter().enumerate() {
            let ch = self.g.k(ch);
            let res = match (lod, off) {
                // ImageOperands Lod (2) then the level, ConstOffset (8) then the ivec2
                (Some(l), Some([ox, oy])) => {
                    let i2 = self.g.m.global(Op::TypeVector, None, &[tu, 2]);
                    let o = self.g.op(Op::CompositeConstruct, i2, &[ox, oy]);
                    self.g.op(Op::ImageGather, v4, &[si, coord, ch, 10, l, o])
                }
                (Some(l), None) => self.g.op(Op::ImageGather, v4, &[si, coord, ch, 2, l]),
                (None, Some([ox, oy])) => {
                    let i2 = self.g.m.global(Op::TypeVector, None, &[tu, 2]);
                    let o = self.g.op(Op::CompositeConstruct, i2, &[ox, oy]);
                    self.g.op(Op::ImageGather, v4, &[si, coord, ch, 8, o])
                }
                (None, None) => self.g.op(Op::ImageGather, v4, &[si, coord, ch]),
            };
            for k in 0..4 {
                let x = self.g.op(Op::CompositeExtract, tf, &[res, k]);
                let bits = self.g.as_bits(x);
                out.push(self.lane_result(c, j * 4 + k as usize, bits));
            }
        }
        Ok(Some(out))
    }

    /// `image_gather4_lz` without quad derivatives: the four texels of the 2x2 block at LOD 0,
    /// as `((x0, y0), (x1, y0), (x0, y1), (x1, y1))` in the gather's order.
    fn gather_fetched(
        &mut self,
        c: &Ctx<Gen>,
        chans: Vec<u32>,
        coord: &u32,
        dim: u8,
        lod: Option<u32>,
        off: Option<[u32; 2]>,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        let ns = c.srcs.len();
        let (_, arrayed, _) = Self::image_dim(dim).expect("a dimension that was checked");
        let (tex, img) = self.texture_array(dim);
        let index = self.bits_of(c.srcs[ns - 1][0]);
        self.non_uniform(index);
        let image = self.array_element(tex, img, index);
        let tu = self.g.t_u32();
        let tf = self.g.t_f32();
        self.g.m.capability(Capability::ImageQuery);
        let ncomp = if arrayed != 0 { 3 } else { 2 };
        let tu2 = self.g.m.global(Op::TypeVector, None, &[tu, ncomp]);
        let zero = self.g.k(0);
        // the explicit gather's level is a float (the ISA passes it to the hardware's filter);
        // `OpImageQuerySizeLod` wants the integer mip level
        let lod = match lod {
            Some(l) => self.g.op(Op::ConvertFToU, tu, &[l]),
            None => zero,
        };
        let size = self.g.op(Op::ImageQuerySizeLod, tu2, &[image, lod]);
        let sw = self.g.op(Op::CompositeExtract, tu, &[size, 0]);
        let sh = self.g.op(Op::CompositeExtract, tu, &[size, 1]);
        let cw = self.g.op(Op::CompositeExtract, tf, &[*coord, 0]);
        let chf = self.g.op(Op::CompositeExtract, tf, &[*coord, 1]);
        let half = self.g.fconst(0.5);
        let one = self.g.fconst(1.0);
        let scaled = |t: &mut Self, c: u32, size: u32| {
            let s = t.g.op(Op::ConvertUToF, tf, &[size]);
            let x = t.g.op(Op::FMul, tf, &[c, s]);
            t.g.op(Op::FSub, tf, &[x, half])
        };
        let fx = scaled(self, cw, sw);
        let fy = scaled(self, chf, sh);
        let mut ix = self.g.op(Op::ConvertFToS, tu, &[fx]);
        let mut iy = self.g.op(Op::ConvertFToS, tu, &[fy]);
        if let Some([ox, oy]) = off {
            ix = self.g.op(Op::IAdd, tu, &[ix, ox]);
            iy = self.g.op(Op::IAdd, tu, &[iy, oy]);
        }
        let layer = if arrayed != 0 {
            let lf = self.g.op(Op::CompositeExtract, tf, &[*coord, 2]);
            let l = self.g.op(Op::ConvertFToS, tu, &[lf]);
            let count = self.g.op(Op::CompositeExtract, tu, &[size, 2]);
            let one_i = self.g.k(1);
            let max_l = self.g.op(Op::ISub, tu, &[count, one_i]);
            Some((l, max_l))
        } else {
            None
        };
        let one_i = self.g.k(1);
        let max_w = self.g.op(Op::ISub, tu, &[sw, one_i]);
        let max_h = self.g.op(Op::ISub, tu, &[sh, one_i]);
        let clamp = |t: &mut Self, v: u32, max: u32| {
            let z = t.g.k(0);
            let tb = t.g.t_bool();
            let below = t.g.op(Op::SLessThan, tb, &[v, z]);
            let v = t.g.select(below, z, v);
            let above = t.g.op(Op::SGreaterThan, tb, &[v, max]);
            t.g.select(above, max, v)
        };
        let tb = self.g.t_bool();
        let _ = tb;
        let one_again = one;
        let _ = one_again;
        let v4 = self.vec4(Class::Float);
        let mut out = Vec::new();
        for (j, ch) in chans.into_iter().enumerate() {
            for d in 0..4u32 {
                let dx = self.g.k(d & 1);
                let dy = self.g.k(d >> 1);
                let x = self.g.op(Op::IAdd, tu, &[ix, dx]);
                let y = self.g.op(Op::IAdd, tu, &[iy, dy]);
                let x = clamp(self, x, max_w);
                let y = clamp(self, y, max_h);
                let tc = match layer {
                    Some((l, max_l)) => {
                        let l = clamp(self, l, max_l);
                        self.g.op(Op::CompositeConstruct, tu2, &[x, y, l])
                    }
                    None => self.g.op(Op::CompositeConstruct, tu2, &[x, y]),
                };
                // the fetch takes the level as an operand
                let texel = self.g.op(Op::ImageFetch, v4, &[image, tc, 2, lod]);
                let x = self.g.op(Op::CompositeExtract, tf, &[texel, ch]);
                let bits = self.g.as_bits(x);
                out.push(self.lane_result(c, j * 4 + d as usize, bits));
            }
        }
        Ok(Some(out))
    }

    fn image_sample(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        if name == "image_get_resinfo" {
            return self.image_resinfo(c);
        }
        if name.starts_with("image_gather4") {
            return self.image_gather(c);
        }
        if let Some(op) = name.strip_prefix("image_atomic_") {
            return self.image_atomic(c, op);
        }
        // the `_o` forms carry texel offsets after the coordinates
        let (offset, name) = match name.strip_suffix("_o") {
            Some(b) => (true, b),
            None => (false, name),
        };
        // (explicit level, level 0, depth compare, explicit gradients, bias)
        let (explicit, zero_lod, dref, grad, bias) = match name {
            "image_sample" => (false, false, false, false, false),
            "image_sample_l" => (true, false, false, false, false),
            "image_sample_lz" | "image_get_lod" => (true, true, false, false, false),
            // a depth compare: the address carries the comparison value after the coordinates
            "image_sample_c" => (false, false, true, false, false),
            "image_sample_c_lz" | "image_sample_c_l" => (true, true, true, false, false),
            // the gradients / the bias follow the coordinates in the address
            "image_sample_d" => (true, false, false, true, false),
            // gradients plus a depth compare
            "image_sample_d_cl" | "image_sample_c_d" => (true, false, true, true, false),
            "image_sample_b" => (false, false, false, false, true),
            _ => return Ok(None),
        };
        let m = i.img;
        if m.a16 && grad {
            return refuse(&format!("{name} with a16 gradients"));
        }
        let Some((_, _, ncoord)) = Self::image_dim(m.dim) else {
            return refuse(&format!("{name} on dimension {}", m.dim));
        };
        let ns = c.srcs.len();
        if ns < 3 || c.srcs[ns - 2].len() < 8 || c.srcs[ns - 1].len() < 4 {
            return bad("an image sample whose operands do not match its form");
        }
        let nlod = usize::from(name == "image_sample_l");
        // a cube or array image samples with two gradients (the array axis has none)
        let ngrad = if grad {
            match m.dim {
                0 => 1usize,
                1 => 2,
                2 => 3,
                _ => 2,
            }
        } else {
            0
        };
        let extra =
            ngrad * (if grad { 2 } else { 0 }) + usize::from(bias) + usize::from(dref) + nlod;
        // an a16 sample packs two 16-bit coordinates per dword
        let ncoord_words = if m.a16 {
            (ncoord as usize).div_ceil(2)
        } else {
            ncoord as usize
        };
        let addr = &c.srcs[ns - 3];
        // the `_o` address carries one packed dword of 8-bit signed texel offsets
        let noff = usize::from(offset);
        if addr.len() != ncoord_words + extra + noff {
            return refuse(&format!("{name} with an address of {} dwords", addr.len()));
        }
        let offset_vec = if offset {
            let tu = self.g.t_u32();
            let packed = self.bits_of(addr[ncoord_words + extra]);
            // the operand is an integer vector: use the dwords' own (unsigned) type
            let tv = self.g.m.global(Op::TypeVector, None, &[tu, ncoord]);
            let mut comps = Vec::new();
            for k in 0..ncoord as usize {
                let sh = self.g.k(8 * k as u32);
                let x = self.g.op(Op::ShiftRightLogical, tu, &[packed, sh]);
                let mask = self.g.k(0xff);
                let x = self.g.op(Op::BitwiseAnd, tu, &[x, mask]);
                // sign-extend the 8-bit offset
                let sh24 = self.g.k(24);
                let x = self.g.op(Op::ShiftLeftLogical, tu, &[x, sh24]);
                let x = self.g.op(Op::ShiftRightArithmetic, tu, &[x, sh24]);
                comps.push(x);
            }
            Some(self.g.op(Op::CompositeConstruct, tv, &comps))
        } else {
            None
        };
        // the tfe / lwe status dwords follow the channel results
        let trailer = if m.tfe { 1 } else { 0 } + usize::from(m.lwe);
        let is_vertex = matches!(self.io(), StageIo::Vertex(_));
        if is_vertex && !explicit {
            return refuse("image_sample in a vertex stage");
        }
        // A compute program has no quad derivatives: the sample takes LOD 0 instead (the
        // derivative-based mip choice is lost, which a compute sample of a known level does
        // not need).
        let compute_implicit = matches!(self.io(), StageIo::Compute(_)) && !explicit;
        let chans: Vec<u32> = (0..4).filter(|ch| m.dmask >> ch & 1 != 0).collect();
        let words = chans.len().div_ceil(if m.d16 { 2 } else { 1 });
        if words + trailer != c.inst.dsts.len() {
            return bad("an image sample whose results do not match its dmask");
        }
        let si = self.sampled_image(c)?;
        // the coordinates
        let tf = self.g.t_f32();
        let mut cs = Vec::new();
        for k in 0..ncoord as usize {
            let bits = self.bits_of(addr[if m.a16 { k / 2 } else { k }]);
            if m.a16 {
                // the 16-bit coordinates of a dword, in order
                let tu = self.g.t_u32();
                let sh = self.g.k(16 * (k as u32 % 2));
                let x = self.g.op(Op::ShiftRightLogical, tu, &[bits, sh]);
                let half = self.g.k(0xffff);
                let x = self.g.op(Op::BitwiseAnd, tu, &[x, half]);
                let f = self.g.unpack_half(x);
                cs.push(self.g.as_f32(f));
            } else {
                cs.push(self.g.as_f32(bits));
            }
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
        // a dynamic texel offset: Vulkan allows it only for gathers, so the sample asks at
        // `coord + offset / size` instead
        let coord = if let Some(off) = offset_vec {
            let (_, img_ty) = self.texture_array(m.dim);
            let image_id = self.g.op(Op::Image, img_ty, &[si]);
            // the size query's result has one component per coordinate (a cube has two: its
            // direction is three)
            let sd = if m.dim == 3 { 2 } else { ncoord };
            let tu = self.g.t_u32();
            let size_ty = if sd == 1 {
                tu
            } else {
                self.g.m.global(Op::TypeVector, None, &[tu, sd])
            };
            self.g.m.capability(Capability::ImageQuery);
            // the query takes an integer level of detail
            let lod0 = self.g.k(0);
            let size = self.g.op(Op::ImageQuerySizeLod, size_ty, &[image_id, lod0]);
            // the size as floats, then the per-axis texel-UV delta
            let mut sf = Vec::new();
            for k in 0..ncoord as usize {
                let c = if sd == 1 {
                    size
                } else {
                    // an extract index is a literal
                    self.g.op(Op::CompositeExtract, tu, &[size, k as u32])
                };
                let c = self.g.op(Op::ConvertUToF, tf, &[c]);
                sf.push(c);
            }
            let mut of = Vec::new();
            for k in 0..ncoord as usize {
                let c = if sd == 1 {
                    off
                } else {
                    self.g.op(Op::CompositeExtract, tu, &[off, k as u32])
                };
                of.push(self.g.op(Op::ConvertSToF, tf, &[c]));
            }
            let mut delta = Vec::new();
            for k in 0..ncoord as usize {
                delta.push(self.g.op(Op::FDiv, tf, &[of[k], sf[k]]));
            }
            if sd == 1 {
                self.g.op(Op::FAdd, tf, &[coord, delta[0]])
            } else {
                let tv = self.g.m.global(Op::TypeVector, None, &[tf, ncoord]);
                let shift = self.g.op(Op::CompositeConstruct, tv, &delta);
                self.g.op(Op::FAdd, tv, &[coord, shift])
            }
        } else {
            coord
        };
        if name == "image_get_lod" {
            // `OpImageQueryLod`: x is the mipmap array index, y the primary LOD. The console
            // instruction returns two dwords; the first is the LOD (y) and the second the
            // index (x) **[unverified]**.
            self.g.m.capability(Capability::ImageQuery);
            let f2 = self.g.t_v2();
            let tf = self.g.t_f32();
            let q = self.g.op(Op::ImageQueryLod, f2, &[si, coord]);
            let mut out = Vec::new();
            for (j, ch) in chans.into_iter().enumerate() {
                let comp = if ch == 0 { 1 } else { 0 };
                let x = self.g.op(Op::CompositeExtract, tf, &[q, comp]);
                let bits = self.g.as_bits(x);
                out.push(self.lane_result(c, j, bits));
            }
            return Ok(Some(out));
        }
        let v4 = self.vec4(Class::Float);
        let res = if grad {
            // the address holds the x and y gradients after the coordinates
            let (n, ng) = (ncoord as usize, ngrad);
            let mut axes = Vec::new();
            for axis in 0..2 {
                let mut g = Vec::new();
                for k in 0..ng {
                    let bits = self.bits_of(addr[n + axis * ng + k]);
                    g.push(self.g.as_f32(bits));
                }
                let v = if g.len() == 1 {
                    g[0]
                } else {
                    let tv = self.g.m.global(Op::TypeVector, None, &[tf, g.len() as u32]);
                    self.g.op(Op::CompositeConstruct, tv, &g)
                };
                // a cube's gradient is a 3-component direction derivative: the console's two
                // UV components are the first two, the third along the direction is zero
                let v = if m.dim == 3 {
                    let tv3 = self.g.m.global(Op::TypeVector, None, &[tf, 3]);
                    let (x, y) = (
                        self.g.op(Op::CompositeExtract, tf, &[v, 0]),
                        self.g.op(Op::CompositeExtract, tf, &[v, 1]),
                    );
                    let z = self.g.fconst(0.0);
                    self.g.op(Op::CompositeConstruct, tv3, &[x, y, z])
                } else {
                    v
                };
                axes.push(v);
            }
            // ImageOperands Grad (4) then the x and y gradients
            let tf2 = self.g.t_f32();
            let _ = tf2;
            let v4f = self.vec4(Class::Float);
            let mut ops = vec![
                si,
                coord,
                4 | if offset { 0x10 } else { 0 },
                axes[0],
                axes[1],
            ];
            if let Some(o) = offset_vec {
                ops.push(o);
            }
            self.g.op(Op::ImageSampleExplicitLod, v4f, &ops)
        } else if bias {
            let bits = self.bits_of(addr[ncoord_words]);
            let b = self.g.as_f32(bits);
            let v4f = self.vec4(Class::Float);
            // ImageOperands Bias (1) then the bias, the offset last
            self.g
                .op(Op::ImageSampleImplicitLod, v4f, &[si, coord, 1, b])
        } else if dref {
            // the compare value follows the coordinates; the level is 0
            let bits = self.bits_of(addr[ncoord_words]);
            let d = self.g.as_f32(bits);
            let lod = self.g.fconst(0.0);
            let tf = self.g.t_f32();
            let mut ops = vec![si, coord, d, 2 | if offset { 0x10 } else { 0 }, lod];
            if let Some(o) = offset_vec {
                ops.push(o);
            }
            let r = self.g.op(Op::ImageSampleDrefExplicitLod, tf, &ops);
            let mut out = Vec::new();
            let bits = self.g.as_bits(r);
            for j in 0..chans.len() {
                out.push(self.lane_result(c, j, bits));
            }
            return Ok(Some(out));
        } else if !explicit && !compute_implicit {
            self.g.op(Op::ImageSampleImplicitLod, v4, &[si, coord])
        } else if compute_implicit {
            let lod = self.g.fconst(0.0);
            self.g
                .op(Op::ImageSampleExplicitLod, v4, &[si, coord, 2, lod])
        } else {
            let lod = if zero_lod {
                self.g.fconst(0.0)
            } else {
                let bits = self.bits_of(addr[ncoord_words]);
                self.g.as_f32(bits)
            };
            // ImageOperands Lod
            self.g
                .op(Op::ImageSampleExplicitLod, v4, &[si, coord, 2, lod])
        };
        let mut out = Vec::new();
        if m.d16 {
            // two channels per dword, the dmask's first channel in the low half
            for (k, pair) in chans.chunks(2).enumerate() {
                let lo = self.g.op(Op::CompositeExtract, tf, &[res, pair[0]]);
                let lo = self.g.as_bits(lo);
                let hi = match pair.get(1) {
                    Some(&ch) => {
                        let x = self.g.op(Op::CompositeExtract, tf, &[res, ch]);
                        self.g.as_bits(x)
                    }
                    None => self.g.k(0),
                };
                let v = self.g.pack_half2(lo, hi);
                out.push(self.lane_result(c, k, v));
            }
        } else {
            for (j, ch) in chans.into_iter().enumerate() {
                let x = self.g.op(Op::CompositeExtract, tf, &[res, ch]);
                let bits = self.g.as_bits(x);
                out.push(self.lane_result(c, j, bits));
            }
        }
        Ok(Some(out))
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
        let tu = self.g.t_u32();
        // sampled 2 (storage), format Unknown; the dwords are integers (a float store or load
        // bit casts them), so an integer atomic can name the same image
        let img = self
            .g
            .m
            .global(Op::TypeImage, None, &[tu, d, 0, arrayed, 0, 2, 0]);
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

    /// The storage images again, as `OpImageTexelPointer` needs them: a Vulkan atomic requires
    /// a typed R32*/R64* image format, where `storage_array` is format-unknown.
    fn atomic_array(&mut self, dim: u8) -> (u32, u32) {
        if let Some(&t) = self.res().atomic_images.get(&dim) {
            return t;
        }
        let (d, arrayed, _) = Self::image_dim(dim).expect("a dimension that was checked");
        // a runtime array in a descriptor needs its capability too, or the variable is illegal
        self.g.m.capability(Capability::RuntimeDescriptorArray);
        self.g
            .m
            .capability(Capability::StorageImageArrayNonUniformIndexing);
        let tu = self.g.t_u32();
        // R32ui = 33: the u32 storage images the title's atomics run on
        let img = self
            .g
            .m
            .global(Op::TypeImage, None, &[tu, d, 0, arrayed, 0, 2, 33]);
        let arr = self.g.m.global(Op::TypeRuntimeArray, None, &[img]);
        let var = self.global(StorageClass::UniformConstant, arr);
        self.g
            .m
            .decorate(var, Decoration::DescriptorSet, &[SET_BINDLESS]);
        self.g.m.decorate(var, Decoration::Binding, &[BIND_ATOMIC]);
        self.g.m.name(var, &format!("atomic_images_dim{dim}"));
        self.res().atomic_images.insert(dim, (var, img));
        (var, img)
    }

    /// `image_load*` / `image_store*` on a table slot: an SRV is fetched (`OpImageFetch`) and a
    /// UAV read (`OpImageRead`) or written (`OpImageWrite`), by the registry index in the slot.
    /// `image_atomic_*`: an integer atomic on the texel of a storage image at the address (the
    /// storage images are declared with an integer sampled type, so the texel pointer fits).
    fn image_atomic(&mut self, c: &Ctx<Gen>, op: &str) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let m = i.img;
        if m.d16 || m.tfe || m.lwe {
            return refuse(&format!("{name} with d16, tfe or lwe"));
        }
        let dim = match m.dim {
            0 | 1 | 2 | 5 => m.dim,
            d => return refuse(&format!("{name} on dimension {d}")),
        };
        let (_, _, ncoord) = Self::image_dim(dim).expect("a dimension that was checked");
        let ns = c.srcs.len();
        if ns != 3 || c.srcs[ns - 1].len() < 8 {
            return bad("an image atomic whose operands do not match its form");
        }
        let (spirv_op, operand) = match op {
            "add" => (Op::AtomicIAdd, true),
            "sub" => (Op::AtomicISub, true),
            "smin" => (Op::AtomicSMin, true),
            "umin" => (Op::AtomicUMin, true),
            "smax" => (Op::AtomicSMax, true),
            "umax" => (Op::AtomicUMax, true),
            "and" => (Op::AtomicAnd, true),
            "or" => (Op::AtomicOr, true),
            "xor" => (Op::AtomicXor, true),
            "swap" => (Op::AtomicExchange, true),
            "cmpswap" => (Op::AtomicCompareExchange, true),
            "inc" => (Op::AtomicIIncrement, false),
            "dec" => (Op::AtomicIDecrement, false),
            _ => return refuse(name),
        };
        let addr = &c.srcs[ns - 2];
        let tu = self.g.t_u32();
        let mut comps = Vec::new();
        for k in 0..ncoord as usize {
            let Some(&a) = addr.get(k) else {
                return refuse(&format!("{name} with an address of {} dwords", addr.len()));
            };
            comps.push(self.bits_of(a));
        }
        let coord = if ncoord == 1 {
            comps[0]
        } else {
            let tv = self.g.m.global(Op::TypeVector, None, &[tu, ncoord]);
            self.g.op(Op::CompositeConstruct, tv, &comps)
        };
        let index = self.bits_of(c.srcs[ns - 1][0]);
        self.non_uniform(index);
        let (var, img) = self.atomic_array(dim);
        // `OpImageTexelPointer` names the image through its descriptor pointer
        let pst = self.g.t_ptr(StorageClass::UniformConstant, img);
        let image = self.g.op(Op::AccessChain, pst, &[var, index]);
        let p = self.g.t_ptr(StorageClass::Image, tu);
        let zero = self.g.k(0);
        let ptr = self.g.op(Op::ImageTexelPointer, p, &[image, coord, zero]);
        // Device scope, relaxed
        let (scope, relaxed) = (self.g.k(1), self.g.k(0));
        let old = if matches!(spirv_op, Op::AtomicCompareExchange) {
            // the console's compare-swap: VDATA0 is the new value, VDATA1 the comparator
            let Some(&new) = c.srcs[1].first() else {
                return bad("an image compare-swap without its value");
            };
            let Some(&cmp) = c.srcs[1].get(1) else {
                return bad("an image compare-swap without its comparator");
            };
            let (new, cmp) = (self.bits_of(new), self.bits_of(cmp));
            self.g.op(
                Op::AtomicCompareExchange,
                tu,
                &[ptr, scope, relaxed, relaxed, new, cmp],
            )
        } else if operand {
            let Some(&v) = c.srcs[1].first() else {
                return bad("an image atomic without its value");
            };
            let v = self.bits_of(v);
            self.g.op(spirv_op, tu, &[ptr, scope, relaxed, v])
        } else {
            self.g.op(spirv_op, tu, &[ptr, scope, relaxed])
        };
        if c.inst.dsts.is_empty() {
            return Ok(Some(Vec::new()));
        }
        if c.inst.dsts.len() == 2 {
            // the console's two-channel atomic is a 64-bit one; one 32-bit atomic on the first
            // channel keeps the module valid (the second channel's update is not emulated)
            let zero = self.g.k(0);
            return Ok(Some(vec![
                self.lane_result(c, 0, old),
                self.lane_result(c, 1, zero),
            ]));
        }
        Ok(Some(vec![self.lane_result(c, 0, old)]))
    }

    fn image_ls(&mut self, c: &Ctx<Gen>, store: bool) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let mip = name.ends_with("_mip");
        let base = if store { "image_store" } else { "image_load" };
        if name.strip_suffix("_mip").unwrap_or(name) != base {
            return Ok(None);
        }
        let m = i.img;
        if store && (m.d16 || m.tfe || m.lwe) {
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
        let origin = match rsrc.first() {
            Some(Src::Val(v)) => self.res().analysis.origin.get(v).copied(),
            _ => None,
        };
        if let Some((sgpr, offset)) = origin {
            if std::env::var_os("NATIV64_ORIGINS").is_some() {
                eprintln!("origin: {name} user sgpr {sgpr} table offset {offset} bytes");
            }
        }
        // Only compute programs carry used-resource rows. A load in a vertex or pixel
        // program is taken as a read of an SRV (a typed texture fetch) [unverified: a UAV
        // load in a graphics stage would be read through the wrong binding]; a load whose
        // table offset is not a constant is taken as one too (a store must name a UAV).
        // a store can only reach a UAV (D3D12 has no SRV stores): when the used rows do not
        // name the slot, a load is read as an SRV and a store as a UAV
        let kind = origin
            .and_then(|(sgpr, offset)| self.io().descriptor_kind(sgpr, offset))
            .or(Some(if store { 3 } else { 0 }));
        let Some(kind) = kind else {
            return refuse("an image whose table slot no used-resource row names");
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
        let u4 = self.vec4(Class::Uint);
        if store {
            let (var, img) = self.storage_array(dim);
            let image = self.array_element(var, img, index);
            if c.srcs[0].len() != 4 {
                return bad("an image store whose data is not four dwords");
            }
            let mut chans = Vec::new();
            for &d in &c.srcs[0] {
                chans.push(self.bits_of(d));
            }
            let texel = self.g.op(Op::CompositeConstruct, u4, &chans);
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
            let u4 = self.vec4(Class::Uint);
            self.g.op(Op::ImageRead, u4, &[image, coord])
        };
        let chans: Vec<u32> = (0..4).filter(|ch| m.dmask >> ch & 1 != 0).collect();
        let words = chans.len().div_ceil(if m.d16 { 2 } else { 1 });
        let trailer = if m.tfe { 1 } else { 0 } + usize::from(m.lwe);
        if words + trailer != c.inst.dsts.len() {
            return bad("an image load whose results do not match its dmask");
        }
        let mut out = Vec::new();
        if m.d16 {
            if kind != 0 {
                return refuse("a d16 image load of a UAV");
            }
            // two channels per dword, the dmask's first channel in the low half
            for (k, pair) in chans.chunks(2).enumerate() {
                let lo = self.g.op(Op::CompositeExtract, tf, &[res, pair[0]]);
                let lo = self.g.as_bits(lo);
                let hi = match pair.get(1) {
                    Some(&ch) => {
                        let x = self.g.op(Op::CompositeExtract, tf, &[res, ch]);
                        self.g.as_bits(x)
                    }
                    None => self.g.k(0),
                };
                let v = self.g.pack_half2(lo, hi);
                out.push(self.lane_result(c, k, v));
            }
        } else {
            for (j, ch) in chans.into_iter().enumerate() {
                // a texture fetch gives floats, a storage read the dwords themselves
                let bits = if kind == 0 {
                    let x = self.g.op(Op::CompositeExtract, tf, &[res, ch]);
                    self.g.as_bits(x)
                } else {
                    let dword = self.g.t_u32();
                    self.g.op(Op::CompositeExtract, dword, &[res, ch])
                };
                out.push(self.lane_result(c, j, bits));
            }
        }
        // the tfe / lwe status dwords (no failure, no level warning)
        for k in 0..trailer {
            let zero = self.g.k(0);
            out.push(self.lane_result(c, words + k, zero));
        }
        Ok(Some(out))
    }

    fn cross3(&mut self, a: [u32; 3], b: [u32; 3]) -> [u32; 3] {
        let t = self.g.t_f32();
        let mut out = [0u32; 3];
        for (c, slot) in out.iter_mut().enumerate() {
            let (i, j) = ((c + 1) % 3, (c + 2) % 3);
            let x0 = self.g.op(Op::FMul, t, &[a[i], b[j]]);
            let x1 = self.g.op(Op::FMul, t, &[a[j], b[i]]);
            *slot = self.g.op(Op::FSub, t, &[x0, x1]);
        }
        out
    }

    fn dot3(&mut self, a: [u32; 3], b: [u32; 3]) -> u32 {
        let t = self.g.t_f32();
        let p0 = self.g.op(Op::FMul, t, &[a[0], b[0]]);
        let p1 = self.g.op(Op::FMul, t, &[a[1], b[1]]);
        let p2 = self.g.op(Op::FMul, t, &[a[2], b[2]]);
        let s0 = self.g.op(Op::FAdd, t, &[p0, p1]);
        self.g.op(Op::FAdd, t, &[s0, p2])
    }

    fn fmax(&mut self, a: u32, b: u32) -> u32 {
        let t = self.g.t_f32();
        self.g.ext(t, GL::FMax, &[a, b])
    }

    fn fmin(&mut self, a: u32, b: u32) -> u32 {
        let t = self.g.t_f32();
        self.g.ext(t, GL::FMin, &[a, b])
    }

    fn land(&mut self, a: u32, b: u32) -> u32 {
        let t = self.g.t_bool();
        self.g.op(Op::LogicalAnd, t, &[a, b])
    }

    fn fcmpv(&mut self, op: FCmp, a: u32, b: u32) -> u32 {
        self.g.fcmp(op, a, b)
    }

    fn pick(&mut self, c: u32, a: u32, b: u32) -> u32 {
        self.g.select(c, a, b)
    }

    /// The four child ids and near distances of one box node (`box32` = type 5, else type 4),
    /// with the children beyond `tmax` or empty dropped.
    #[allow(clippy::too_many_arguments)]
    fn bvh_box(
        &mut self,
        at: u32,
        ok: u32,
        box32: bool,
        tmax: u32,
        o: [u32; 3],
        inv: [u32; 3],
        sort: u32,
    ) -> R<([u32; 4], [u32; 4])> {
        let tu = self.g.t_u32();
        let chunks = if box32 { 7usize } else { 4usize };
        let mut words = Vec::with_capacity(chunks * 4);
        for j in 0..chunks {
            let a = self.add_k64(at, 16 * j as u64);
            for k in 0..4 {
                let addr = self.add_k64(a, 4 * k as u64);
                let w = self.guarded_load(addr, ok)?;
                words.push(w);
            }
        }
        let pinf = self.g.fconst(f32::INFINITY);
        let ninf = self.g.fconst(f32::NEG_INFINITY);
        let ones = self.g.k(u32::MAX);
        let zero = self.g.k(0);
        let (mut tn, mut id) = ([pinf; 4], [ones; 4]);
        for k in 0..4usize {
            let (mn, mx) = if box32 {
                // the box stores its bounds as float bits; the loads are u32, so read them
                // as floats (using the words directly made the module invalid SPIR-V)
                let b = 4 + 6 * k;
                let (w0, w1, w2) = (words[b], words[b + 1], words[b + 2]);
                let (w3, w4, w5) = (words[b + 3], words[b + 4], words[b + 5]);
                (
                    [self.g.as_f32(w0), self.g.as_f32(w1), self.g.as_f32(w2)],
                    [self.g.as_f32(w3), self.g.as_f32(w4), self.g.as_f32(w5)],
                )
            } else {
                let b = 4 + 3 * k;
                let bit = (32 * b) as u32;
                // `unpack_half` gives the half's bits; the box arithmetic wants the float
                let f = |s: &mut Self, off: u32| {
                    let w = s.unpack_half(&words, off);
                    s.g.as_f32(w)
                };
                let (m0, m1, m2) = (f(self, bit), f(self, bit + 16), f(self, bit + 32));
                let (x0, x1, x2) = (f(self, bit + 48), f(self, bit + 64), f(self, bit + 80));
                ([m0, m1, m2], [x0, x1, x2])
            };
            let t = self.g.t_f32();
            let d1 = [
                self.g.op(Op::FSub, t, &[mn[0], o[0]]),
                self.g.op(Op::FSub, t, &[mn[1], o[1]]),
                self.g.op(Op::FSub, t, &[mn[2], o[2]]),
            ];
            let t1 = [
                self.g.op(Op::FMul, t, &[d1[0], inv[0]]),
                self.g.op(Op::FMul, t, &[d1[1], inv[1]]),
                self.g.op(Op::FMul, t, &[d1[2], inv[2]]),
            ];
            let d2 = [
                self.g.op(Op::FSub, t, &[mx[0], o[0]]),
                self.g.op(Op::FSub, t, &[mx[1], o[1]]),
                self.g.op(Op::FSub, t, &[mx[2], o[2]]),
            ];
            let t2 = [
                self.g.op(Op::FMul, t, &[d2[0], inv[0]]),
                self.g.op(Op::FMul, t, &[d2[1], inv[1]]),
                self.g.op(Op::FMul, t, &[d2[2], inv[2]]),
            ];
            let mut lo = [pinf; 3];
            let mut hi = [pinf; 3];
            for c in 0..3 {
                let ge = self.fcmpv(FCmp::OGe, o[c], mn[c]);
                let le = self.fcmpv(FCmp::OLe, o[c], mx[c]);
                let slab = self.land(ge, le);
                // an infinite inverse direction: the origin decides
                let m = self.g.k(0x7fffffff);
                // `inv` is a float now (it is used as one below): test its exponent bits
                let inv_bits = self.g.as_bits(inv[c]);
                let ab = self.g.op(Op::BitwiseAnd, tu, &[inv_bits, m]);
                let p = self.g.k(0x7f800000);
                let tb = self.g.t_bool();
                let inf = self.g.op(Op::IEqual, tb, &[ab, p]);
                let l0 = self.pick(slab, ninf, pinf);
                let h0 = self.pick(slab, pinf, ninf);
                let mn_t = self.fmin(t1[c], t2[c]);
                let mx_t = self.fmax(t1[c], t2[c]);
                lo[c] = self.pick(inf, l0, mn_t);
                hi[c] = self.pick(inf, h0, mx_t);
            }
            let a01 = self.fmax(lo[0], lo[1]);
            let a = self.fmax(a01, lo[2]);
            let b01 = self.fmin(hi[0], hi[1]);
            let b = self.fmin(b01, hi[2]);
            let tb = self.g.t_bool();
            let cv = self.g.op(Op::INotEqual, tb, &[words[k], ones]);
            let mut all = cv;
            for c in 0..3 {
                let le = self.fcmpv(FCmp::OLe, mn[c], mx[c]);
                all = self.land(all, le);
            }
            let inside = self.fcmpv(FCmp::OLe, a, b);
            let b0 = self.fcmpv(FCmp::OGe, b, zero);
            let bt = self.fcmpv(FCmp::OLe, a, tmax);
            let left = self.land(all, inside);
            let right = self.land(b0, bt);
            let hit = self.land(left, right);
            tn[k] = self.pick(hit, a, pinf);
            id[k] = self.pick(hit, words[k], ones);
        }
        // the child order: nearer first when the descriptor asks for sorting
        for (i, j) in [(0usize, 1usize), (2, 3), (0, 2), (1, 3), (1, 2)] {
            let lt = self.fcmpv(FCmp::OLt, tn[j], tn[i]);
            let sw = self.land(sort, lt);
            let (ti, tj) = (self.pick(sw, tn[j], tn[i]), self.pick(sw, tn[i], tn[j]));
            let (ii, ij) = (self.pick(sw, id[j], id[i]), self.pick(sw, id[i], id[j]));
            tn[i] = ti;
            tn[j] = tj;
            id[i] = ii;
            id[j] = ij;
        }
        Ok((id, tn))
    }

    /// One acceleration-structure node of the console's RDNA2 BVH format against the ray:
    /// `image_bvh_intersect_ray` / `image_bvh64_intersect_ray`. The result is four dwords -
    /// a box node's four child node ids, a leaf hit's `(t, det, i, j)`, or the miss pattern;
    /// the shader drives the traversal itself.
    fn bvh(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        if std::env::var_os("NATIV64_NO_BVH").is_some() {
            return refuse("image_bvh_intersect_ray (disabled by NATIV64_NO_BVH)");
        }
        let i = &c.inst.instr;
        let wide = i.name().starts_with("image_bvh64");
        let nv = if wide { 2 } else { 1 };
        if c.srcs.len() < 2 || c.srcs[0].len() < nv + 11 - 1 || c.srcs[1].len() < 2 {
            return bad("a bvh intersection with too few operands");
        }
        let mut vgprs = Vec::with_capacity(c.srcs[0].len());
        for s in &c.srcs[0] {
            vgprs.push(self.bits_of(*s));
        }
        let d0 = self.bits_of(c.srcs[1][0]);
        let d1 = self.bits_of(c.srcs[1][1]);
        let (tu, tb, t64) = (self.g.t_u32(), self.g.t_bool(), self.t64());
        let (seven, k32) = (self.g.k(7), self.g.k(32));
        let node = vgprs[0];
        let ty = self.g.op(Op::BitwiseAnd, tu, &[node, seven]);
        // the descriptor: address = ((w1 & 0xff) << 32 | w0) << 8; the node id counts 8 bytes
        let lo = self.zext(d0);
        let w1lo = {
            let m = self.g.k(0xff);
            self.g.op(Op::BitwiseAnd, tu, &[d1, m])
        };
        let hi = self.zext(w1lo);
        let hi = self.g.op(Op::ShiftLeftLogical, t64, &[hi, k32]);
        let base = self.g.op(Op::BitwiseOr, t64, &[lo, hi]);
        let k8 = self.g.k(8);
        let base = self.g.op(Op::ShiftLeftLogical, t64, &[base, k8]);
        // the descriptor holds the BVH's *title* address; the node reads must go through the
        // import that maps it (reading the title address directly faults the device)
        let (dev_base, _end, in_import) = self.va_to_device(base);
        let nmask = self.g.k(!7u32);
        let nlo = self.g.op(Op::BitwiseAnd, tu, &[node, nmask]);
        let nlo64 = self.zext(nlo);
        let off = if wide {
            let nhi = self.zext(vgprs[1]);
            let nhi = self.g.op(Op::ShiftLeftLogical, t64, &[nhi, k32]);
            self.g.op(Op::BitwiseOr, t64, &[nhi, nlo64])
        } else {
            nlo64
        };
        let k3 = self.g.k(3);
        let off = self.g.op(Op::ShiftLeftLogical, t64, &[off, k3]);
        let at = self.add64(dev_base, off);
        let at = {
            let m = self.k64(!3u64);
            self.g.op(Op::BitwiseAnd, t64, &[at, m])
        };
        let sort = {
            let s = self.g.k(31);
            let s = self.g.op(Op::ShiftRightLogical, tu, &[d1, s]);
            let z = self.g.k(0);
            self.g.op(Op::INotEqual, tb, &[s, z])
        };
        let k = nv;
        // the ray operands are float bits in the VGPRs: read them as floats, or every
        // arithmetic use of them is invalid SPIR-V
        let tmax = self.g.as_f32(vgprs[k]);
        let o = [
            self.g.as_f32(vgprs[k + 1]),
            self.g.as_f32(vgprs[k + 2]),
            self.g.as_f32(vgprs[k + 3]),
        ];
        let dir = [
            self.g.as_f32(vgprs[k + 4]),
            self.g.as_f32(vgprs[k + 5]),
            self.g.as_f32(vgprs[k + 6]),
        ];
        let inv = [
            self.g.as_f32(vgprs[k + 7]),
            self.g.as_f32(vgprs[k + 8]),
            self.g.as_f32(vgprs[k + 9]),
        ];
        let pinf = self.g.fconst(f32::INFINITY);
        let zero_f = self.g.fconst(0.0);
        let zero = self.g.k(0);
        let ones = self.g.k(u32::MAX);
        // box32 (type 5) and box16 (type 4)
        let (id5, _tn5) = self.bvh_box(at, in_import, true, tmax, o, inv, sort)?;
        let (id4, _tn4) = self.bvh_box(at, in_import, false, tmax, o, inv, sort)?;
        // a leaf: two triangles per node, the type names the pair and the rotation
        let mut tri = [zero; 4];
        {
            let (k1, k2, k3) = (self.g.k(1), self.g.k(2), self.g.k(3));
            let t0 = self.g.op(Op::IEqual, tb, &[ty, zero]);
            let t1 = self.g.op(Op::IEqual, tb, &[ty, k1]);
            let t2 = self.g.op(Op::IEqual, tb, &[ty, k2]);
            let t3 = self.g.op(Op::IEqual, tb, &[ty, k3]);
            let ty2 = self.g.op(Op::BitwiseAnd, tu, &[ty, k2]);
            let le1 = self.g.op(Op::IEqual, tb, &[ty2, zero]);
            let (k0, k12, k24, k36, k48) = (
                self.g.k(0),
                self.g.k(12),
                self.g.k(24),
                self.g.k(36),
                self.g.k(48),
            );
            let t1_k12 = self.pick(t1, k12, k24);
            let a0 = self.pick(t0, k0, t1_k12);
            let t3_k48 = self.pick(t3, k48, k36);
            let a1 = self.pick(t0, k12, t3_k48);
            let t2_k48 = self.pick(t2, k48, k0);
            let a2 = self.pick(le1, k24, t2_k48);
            // vertices at at + a0, a1, a2 (16-byte aligned reads)
            // the vertex positions are float bits: read them as floats (their raw words feed
            // the ray arithmetic)
            let zero_f3 = self.g.fconst(0.0);
            let mut verts = [[zero_f3; 3]; 3];
            for (n, a) in [a0, a1, a2].iter().enumerate() {
                let mut words = [zero_f3; 3];
                for (j, w) in words.iter_mut().enumerate() {
                    let off = self.g.k(4 * j as u32);
                    let sum = self.g.op(Op::IAdd, tu, &[*a, off]);
                    let off64 = self.zext(sum);
                    let addr = self.add64(at, off64);
                    let bits = self.guarded_load(addr, in_import)?;
                    *w = self.g.as_f32(bits);
                }
                verts[n] = words;
            }
            let (v0, v1, v2) = (verts[0], verts[1], verts[2]);
            let at60 = self.add_k64(at, 60);
            let tw = self.guarded_load(at60, in_import)?;
            let t = self.g.t_f32();
            let e1 = [
                self.g.op(Op::FSub, t, &[v1[0], v0[0]]),
                self.g.op(Op::FSub, t, &[v1[1], v0[1]]),
                self.g.op(Op::FSub, t, &[v1[2], v0[2]]),
            ];
            let e2 = [
                self.g.op(Op::FSub, t, &[v2[0], v0[0]]),
                self.g.op(Op::FSub, t, &[v2[1], v0[1]]),
                self.g.op(Op::FSub, t, &[v2[2], v0[2]]),
            ];
            let p = self.cross3(dir, e2);
            let det = self.dot3(e1, p);
            let sv = [
                self.g.op(Op::FSub, t, &[o[0], v0[0]]),
                self.g.op(Op::FSub, t, &[o[1], v0[1]]),
                self.g.op(Op::FSub, t, &[o[2], v0[2]]),
            ];
            let q = self.cross3(sv, e1);
            let bi = self.dot3(sv, p);
            let bj = self.dot3(dir, q);
            let dist = self.dot3(e2, q);
            let ij = self.g.op(Op::FAdd, t, &[bi, bj]);
            let dpos = self.fcmpv(FCmp::OGt, det, zero_f);
            let c1 = self.fcmpv(FCmp::OGe, bi, zero_f);
            let c2 = self.fcmpv(FCmp::OGe, bj, zero_f);
            let c3 = self.fcmpv(FCmp::OLe, ij, det);
            let c12 = self.land(c1, c2);
            let hp = self.land(c12, c3);
            let dneg = self.fcmpv(FCmp::OLt, det, zero_f);
            let n1 = self.fcmpv(FCmp::OLe, bi, zero_f);
            let n2 = self.fcmpv(FCmp::OLe, bj, zero_f);
            let n3 = self.fcmpv(FCmp::OGe, ij, det);
            let dn = self.land(dneg, n1);
            let n23 = self.land(n2, n3);
            let hn = self.land(dn, n23);
            let hit = self.pick(dpos, hp, hn);
            let di = self.g.op(Op::FSub, t, &[det, bi]);
            let b0 = self.g.op(Op::FSub, t, &[di, bj]);
            let bc = [b0, bi, bj, zero_f];
            let k3w = self.g.k(3);
            let k2w = self.g.k(2);
            let sh = self.g.op(Op::ShiftLeftLogical, tu, &[ty, k3w]);
            let tid = self.g.op(Op::ShiftRightLogical, tu, &[tw, sh]);
            let s0 = self.g.op(Op::BitwiseAnd, tu, &[tid, k3w]);
            let tid2 = self.g.op(Op::ShiftRightLogical, tu, &[tid, k2w]);
            let s1 = self.g.op(Op::BitwiseAnd, tu, &[tid2, k3w]);
            let mut bci = bc[3];
            for (c, v) in bc.iter().enumerate().take(3) {
                let kc = self.g.k(c as u32);
                let is = self.g.op(Op::IEqual, tb, &[s0, kc]);
                bci = self.pick(is, *v, bci);
            }
            let mut bcj = bc[3];
            for (c, v) in bc.iter().enumerate().take(3) {
                let kc = self.g.k(c as u32);
                let is = self.g.op(Op::IEqual, tb, &[s1, kc]);
                bcj = self.pick(is, *v, bcj);
            }
            // the four result dwords are raw bits (they go into VGPRs), so store the floats'
            // bits, not the float values
            let one_f = self.g.fconst(1.0);
            let bits = |s: &mut Self, v: u32| s.g.as_bits(v);
            let miss = [bits(self, pinf), bits(self, one_f), zero, zero];
            let res = [
                bits(self, dist),
                bits(self, det),
                bits(self, bci),
                bits(self, bcj),
            ];
            for d in 0..4 {
                tri[d] = self.pick(hit, res[d], miss[d]);
            }
        }
        let (k4, k5) = (self.g.k(4), self.g.k(5));
        let is5 = self.g.op(Op::IEqual, tb, &[ty, k5]);
        let is4 = self.g.op(Op::IEqual, tb, &[ty, k4]);
        let is_leaf = self.g.op(Op::ULessThanEqual, tb, &[ty, k3]);
        // the BVH is not readable when its address is not imported: report the miss pattern
        // (a leaf miss), not a traversal into unreadable memory
        let one_f = self.g.fconst(1.0);
        let miss = [self.g.as_bits(pinf), self.g.as_bits(one_f), zero, zero];
        let mut out = Vec::with_capacity(4);
        for d in 0..4 {
            let rest = self.pick(is4, id4[d], ones);
            let boxes = self.pick(is5, id5[d], rest);
            let v = self.pick(is_leaf, tri[d], boxes);
            // the BVH is not readable when its address is not imported: report a miss, not a
            // traversal into unreadable memory
            let v = self.pick(in_import, v, miss[d]);
            out.push(self.lane_result(c, d, v));
        }
        Ok(Some(out))
    }

    fn image_load(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        self.image_ls(c, false)
    }

    fn image_store(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        self.image_ls(c, true)
    }

    // -----------------------------------------------------------------------------------
    // Workgroup memory (chunk 10c)

    /// The workgroup memory: a `u32` array of the record's LDS size.
    fn lds(&mut self) -> R<(u32, u32, StorageClass)> {
        // A console pixel or vertex program has its own LDS; Vulkan has no workgroup memory
        // outside a compute program, so it becomes private scratch there (fine for a program
        // that keeps its own values in it, which is what they do).
        let (bytes, class) = match self.io() {
            StageIo::Compute(cs) => (cs.lds_bytes, StorageClass::Workgroup),
            StageIo::Pixel(ps) => (ps.lds_bytes, StorageClass::Private),
            StageIo::Vertex(vs) => (vs.lds_bytes, StorageClass::Private),
            // a Vulkan mesh shader does have workgroup memory
            StageIo::Mesh(_) => (MIN_LDS * 4, StorageClass::Workgroup),
        };
        // A program that uses LDS without asking for any (a lane exchange through
        // `ds_swizzle_b32`) gets a wave's worth of dwords.
        let n = bytes.div_ceil(4).max(MIN_LDS);
        if let Some(v) = self.res().lds {
            return Ok((v, n, class));
        }
        let tu = self.g.t_u32();
        let len = self.g.k(n);
        let arr = self.g.m.global(Op::TypeArray, None, &[tu, len]);
        let var = self.global(class, arr);
        self.g.m.name(var, "lds");
        self.res().lds = Some(var);
        Ok((var, n, class))
    }

    /// `ds_read*` / `ds_write*` (b32 to b128, the `2` and `2st64` pairs): byte address plus
    /// offset, divided by 4; a dword past the LDS reads 0 and its write is dropped.
    /// The import table (set 0, binding 3): a `u64` array of a count then
    /// `(start, end, device address)` per imported title range.
    fn imports_table(&mut self) -> (u32, u32) {
        if let Some(t) = self.res().imports {
            return t;
        }
        let t64 = self.t64();
        // a runtime array of u64, strided by 8
        let rarr = self.g.m.global(Op::TypeRuntimeArray, None, &[t64]);
        self.g.m.decorate(rarr, Decoration::ArrayStride, &[8]);
        let st = self.g.m.global(Op::TypeStruct, None, &[rarr]);
        self.g.m.decorate(st, Decoration::Block, &[]);
        self.g.m.member_decorate(st, 0, Decoration::Offset, &[0]);
        let var = self.global(StorageClass::StorageBuffer, st);
        self.g
            .m
            .decorate(var, Decoration::DescriptorSet, &[SET_BINDLESS]);
        self.g.m.decorate(var, Decoration::Binding, &[3]);
        self.g.m.name(var, "imports");
        self.res().imports = Some((var, st));
        (var, st)
    }

    /// A word of the import table.
    fn import_word(&mut self, at: u32) -> u32 {
        let t64 = self.t64();
        let p = self.g.t_ptr(StorageClass::StorageBuffer, t64);
        let zero = self.g.k(0);
        let var = self.imports_table().0;
        let ptr = self.g.op(Op::AccessChain, p, &[var, zero, at]);
        self.g.load(t64, ptr)
    }

    /// Translates a title address through the import table: `(device address, range end)` and
    /// whether it was found.
    fn va_to_device(&mut self, va: u32) -> (u32, u32, u32) {
        let (var, _st) = self.imports_table();
        let _ = var;
        let tu = self.g.t_u32();
        let t64 = self.t64();
        let tb = self.g.t_bool();
        let (zero, one, three) = (self.g.k(0), self.g.k(1), self.g.k(3));
        // the count is word 0
        let count = self.import_word(zero);
        let count = self.g.op(Op::UConvert, tu, &[count]);
        // unrolled binary search: the first entry whose start is above `va`
        let mut lo = zero;
        let mut hi = self.g.op(Op::IAdd, tu, &[count, zero]);
        for _ in 0..14 {
            let sum = self.g.op(Op::IAdd, tu, &[lo, hi]);
            let mid = self.g.op(Op::ShiftRightLogical, tu, &[sum, one]);
            let word = self.g.op(Op::IMul, tu, &[mid, three]);
            let word = self.g.op(Op::IAdd, tu, &[word, one]);
            let start = self.import_word(word);
            let le = self.g.op(Op::ULessThanEqual, tb, &[start, va]);
            let next = self.g.op(Op::IAdd, tu, &[mid, one]);
            lo = self.g.select(le, next, lo);
            hi = self.g.select(le, hi, mid);
        }
        // the candidate is the entry before `lo`
        let has = self.g.op(Op::UGreaterThan, tb, &[lo, zero]);
        let idx = self.g.op(Op::ISub, tu, &[lo, one]);
        let safe = self.g.select(has, idx, zero);
        let word = self.g.op(Op::IMul, tu, &[safe, three]);
        let word = self.g.op(Op::IAdd, tu, &[word, one]);
        let start = self.import_word(word);
        let next = self.g.op(Op::IAdd, tu, &[word, one]);
        let end = self.import_word(next);
        let next = self.g.op(Op::IAdd, tu, &[word, three]);
        let dev = self.import_word(next);
        let lt = self.g.op(Op::ULessThan, tb, &[va, end]);
        let ok = self.g.op(Op::LogicalAnd, tb, &[has, lt]);
        let delta = self.g.op(Op::ISub, t64, &[va, start]);
        let addr = self.g.op(Op::IAdd, t64, &[dev, delta]);
        (addr, end, ok)
    }

    /// The low `bits` of a dword, zero- or sign-extended to the dword (masking and arithmetic
    /// shifts, so no 16- or 8-bit integer type is needed).
    fn narrow(&mut self, v: u32, bits: u32, signed: bool) -> u32 {
        let tu = self.g.t_u32();
        if signed {
            let sh = self.g.k(32 - bits);
            let up = self.g.op(Op::ShiftLeftLogical, tu, &[v, sh]);
            self.g.op(Op::ShiftRightArithmetic, tu, &[up, sh])
        } else {
            let mask = self.g.k((1u32 << bits) - 1);
            self.g.op(Op::BitwiseAnd, tu, &[v, mask])
        }
    }

    /// A flat/global atomic: the address is a title address translated through the import
    /// table, the operation an integer atomic.
    fn flat_atomic(&mut self, c: &Ctx<Gen>, op: &str) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        if i.mem.seg == 1 {
            return refuse(&format!("{name} on scratch"));
        }
        // a float min or max needs SPV_EXT_shader_atomic_float_min_max
        let float = matches!(op, "fmin" | "fmax");
        if float {
            self.g.m.extension("SPV_EXT_shader_atomic_float_min_max");
            self.g.m.capability(Capability::AtomicFloat32MinMaxEXT);
        }
        let (spirv_op, _operand) = match op {
            "fmin" => (Op::AtomicFMinEXT, true),
            "fmax" => (Op::AtomicFMaxEXT, true),
            "add" => (Op::AtomicIAdd, true),
            "sub" => (Op::AtomicISub, true),
            "smin" => (Op::AtomicSMin, true),
            "umin" => (Op::AtomicUMin, true),
            "smax" => (Op::AtomicSMax, true),
            "umax" => (Op::AtomicUMax, true),
            "and" => (Op::AtomicAnd, true),
            "or" => (Op::AtomicOr, true),
            "xor" => (Op::AtomicXor, true),
            "inc" => (Op::AtomicIIncrement, false),
            "dec" => (Op::AtomicIDecrement, false),
            "swap" | "wrxchg" => (Op::AtomicExchange, true),
            _ => return refuse(name),
        };
        if c.srcs.is_empty() || c.srcs[0].len() < 2 {
            return bad("a flat atomic without its address");
        }
        let t64 = self.t64();
        let (lo, hi) = (self.bits_of(c.srcs[0][0]), self.bits_of(c.srcs[0][1]));
        let (lo, hi) = (self.zext(lo), self.zext(hi));
        let thirty_two = self.g.k(32);
        let hi = self.g.op(Op::ShiftLeftLogical, t64, &[hi, thirty_two]);
        let addr = self.g.op(Op::BitwiseOr, t64, &[lo, hi]);
        let off = self.k64(u64::from(i.mem.offset as u32));
        let addr = self.add64(addr, off);
        let (dev, _end, ok) = self.va_to_device(addr);
        let tb = self.g.t_bool();
        let ok = self.and(ok, c.active);
        let mut out = Vec::new();
        if let Some(&v) = c.srcs.get(1).and_then(|s| s.first()) {
            let v = self.bits_of(v);
            let v = if float { self.g.as_f32(v) } else { v };
            // a compare-and-swap takes two values
            if op == "cmp_swap" {
                return refuse(name);
            }
            if let Some(&cmp) = c.srcs.get(2).and_then(|s| s.first()) {
                let _ = cmp;
            }
            let old = self.bda_atomic(spirv_op, dev, Some(v), float);
            let old = if float { self.g.as_bits(old) } else { old };
            let zero = self.g.k(0);
            let old = self.g.select(ok, old, zero);
            if !c.inst.dsts.is_empty() {
                out.push(self.lane_result(c, 0, old));
            }
        } else {
            let old = self.bda_atomic(spirv_op, dev, None, float);
            let zero = self.g.k(0);
            let old = self.g.select(ok, old, zero);
            if !c.inst.dsts.is_empty() {
                out.push(self.lane_result(c, 0, old));
            }
        }
        let _ = tb;
        Ok(Some(out))
    }

    /// `global_load_dword*` / `global_store_dword*` / the `flat_` forms: the address is a
    /// title address, translated through the import table to a device address.
    fn flat(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let m = i.mem;
        let name = i.name();
        let base = name
            .strip_prefix("global_")
            .or_else(|| name.strip_prefix("flat_"));
        let Some(rest) = base else {
            return Ok(None);
        };
        if i.mem.seg == 1 {
            return refuse(&format!("{name} on scratch"));
        }
        // a flat/global atomic: the old value is the result when the instruction has one
        if let Some(atomic) = rest.strip_prefix("atomic_") {
            return self.flat_atomic(c, atomic);
        }
        let (load, n) = match rest {
            "load_dword" => (true, 1u32),
            "load_dwordx2" => (true, 2),
            "load_dwordx3" => (true, 3),
            "load_dwordx4" => (true, 4),
            "store_dword" => (false, 1),
            "store_dwordx2" => (false, 2),
            "store_dwordx3" => (false, 3),
            "store_dwordx4" => (false, 4),
            // a byte or a word of the addressed memory, extended to the dword
            "load_ubyte" | "load_sbyte" | "load_ushort" | "load_sshort" => (true, 1),
            _ => return refuse(name),
        };
        let narrow = match rest {
            "load_ubyte" => Some((8, false)),
            "load_sbyte" => Some((8, true)),
            "load_ushort" => Some((16, false)),
            "load_sshort" => Some((16, true)),
            _ => None,
        };
        if c.srcs.is_empty() || c.srcs[0].len() < 2 {
            return bad("a flat access without its address");
        }
        let t64 = self.t64();
        let (lo, hi) = (self.bits_of(c.srcs[0][0]), self.bits_of(c.srcs[0][1]));
        let (lo, hi) = (self.zext(lo), self.zext(hi));
        let thirty_two = self.g.k(32);
        let hi = self.g.op(Op::ShiftLeftLogical, t64, &[hi, thirty_two]);
        let addr = self.g.op(Op::BitwiseOr, t64, &[lo, hi]);
        let off = self.k64(u64::from(m.offset as u32));
        let addr = self.add64(addr, off);
        let (dev, end, ok) = self.va_to_device(addr);
        let tb = self.g.t_bool();
        let mut out = Vec::new();
        let data = if load { 0 } else { 1 };
        for k in 0..n {
            let a = self.add_k64(dev, 4 * u64::from(k));
            let kk = self.k64(4 * u64::from(k));
            let at = self.add64(addr, kk);
            let inside = self.g.op(Op::ULessThanEqual, tb, &[at, end]);
            let ok = self.g.op(Op::LogicalAnd, tb, &[ok, inside]);
            let ok = self.and(ok, c.active);
            if load {
                let v = self.guarded_load(a, ok)?;
                let v = match narrow {
                    Some((bits, signed)) => self.narrow(v, bits, signed),
                    None => v,
                };
                out.push(self.lane_result(c, k as usize, v));
            } else {
                let Some(&d) = c.srcs.get(data).and_then(|s| s.get(k as usize)) else {
                    return bad("a flat store with too few data dwords");
                };
                let d = self.bits_of(d);
                self.guarded(Some(ok), |t| {
                    t.bda_store_u32(a, d);
                    Ok(())
                })?;
            }
        }
        if load {
            Ok(Some(out))
        } else {
            Ok(Some(Vec::new()))
        }
    }

    /// `ds_cmpst_b32` / `ds_cmpst_rtn_b32`: compare the dword with the first data word, store
    /// the second when equal, and (for `_rtn`) return the dword the compare saw.
    fn ds_cmpst(&mut self, c: &Ctx<Gen>, rest: &str) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let rtn = rest.contains("_rtn");
        if !rest.replace("_rtn", "").ends_with("b32") {
            return refuse(name);
        }
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n, class) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(&addr) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("a DS compare-and-swap without its address");
        };
        let Some(&cmp) = c.srcs.get(1).and_then(|s| s.first()) else {
            return bad("a DS compare-and-swap without the compared value");
        };
        let Some(&val) = c.srcs.get(2).and_then(|s| s.first()) else {
            return bad("a DS compare-and-swap without the stored value");
        };
        let addr = self.bits_of(addr);
        let off = self.g.k(i.mem.offset as u32 & 0xffff);
        let byte = self.g.op(Op::IAdd, tu, &[addr, off]);
        let two = self.g.k(2);
        let word = self.g.op(Op::ShiftRightLogical, tu, &[byte, two]);
        let nn = self.g.k(n);
        let inside = self.g.op(Op::ULessThan, tb, &[word, nn]);
        let zero = self.g.k(0);
        let safe = self.g.select(inside, word, zero);
        let p = self.g.t_ptr(class, tu);
        let ptr = self.g.op(Op::AccessChain, p, &[var, safe]);
        let cmp = self.bits_of(cmp);
        let val = self.bits_of(val);
        let ok = self.and(inside, c.active);
        let scope = self.g.k(2);
        let relaxed = self.g.k(0);
        // the compare-exchange's old value has to be read after its selection, so it goes
        // through a function variable
        let pf = self.g.t_ptr(StorageClass::Function, tu);
        let seen_var = self.g.m.id();
        self.g.locals.extend(inst(
            Op::Variable,
            &[pf, seen_var, StorageClass::Function as u32],
        ));
        let zero = self.g.k(0);
        self.g.store(seen_var, zero);
        self.guarded(Some(ok), |t| {
            let seen = t.g.op(
                Op::AtomicCompareExchange,
                tu,
                &[ptr, scope, relaxed, relaxed, val, cmp],
            );
            t.g.store(seen_var, seen);
            Ok(())
        })?;
        let old = self.g.load(tu, seen_var);
        if !rtn {
            return Ok(Some(Vec::new()));
        }
        let zero = self.g.k(0);
        let old = self.g.select(inside, old, zero);
        Ok(Some(vec![self.lane_result(c, 0, old)]))
    }

    /// `ds_write_b16`: the low half of the value goes to the 16-bit field the byte address
    /// names (the dword is read, the half replaced and written back).
    fn ds_write_b16(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n, class) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(&addr) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("a DS write without its address");
        };
        let Some(&data) = c.srcs.get(1).and_then(|s| s.first()) else {
            return bad("a DS write without its data");
        };
        let addr = self.bits_of(addr);
        let off = self.g.k(i.mem.offset as u32 & 0xffff);
        let byte = self.g.op(Op::IAdd, tu, &[addr, off]);
        let two = self.g.k(2);
        let word = self.g.op(Op::ShiftRightLogical, tu, &[byte, two]);
        let nn = self.g.k(n);
        let inside = self.g.op(Op::ULessThan, tb, &[word, nn]);
        let zero = self.g.k(0);
        let safe = self.g.select(inside, word, zero);
        let p = self.g.t_ptr(class, tu);
        let ptr = self.g.op(Op::AccessChain, p, &[var, safe]);
        let data = self.bits_of(data);
        // `_d16_hi` writes the high half of the data where `_b16` writes the low one
        let data = if name.ends_with("_d16_hi") {
            let sixteen = self.g.k(16);
            self.g.op(Op::ShiftRightLogical, tu, &[data, sixteen])
        } else {
            data
        };
        let ok = self.and(inside, c.active);
        self.guarded(Some(ok), |t| {
            let old = t.g.load(tu, ptr);
            // the half: bit 1 of the byte address picks the high half
            let one = t.g.k(1);
            let two = t.g.k(2);
            let bit = t.g.op(Op::BitwiseAnd, tu, &[byte, two]);
            let sh = t.g.op(Op::ShiftLeftLogical, tu, &[bit, one]);
            let high = t.g.op(Op::INotEqual, tb, &[sh, zero]);
            let keep = t.g.k(0xffff);
            let low_half = t.g.op(Op::BitwiseAnd, tu, &[data, keep]);
            let sixteen = t.g.k(16);
            let high_half = t.g.op(Op::ShiftLeftLogical, tu, &[low_half, sixteen]);
            let value = t.g.select(high, high_half, low_half);
            let mask_low = t.g.k(0x0000ffff);
            let mask_high = t.g.k(0xffff0000);
            let mask = t.g.select(high, mask_high, mask_low);
            let kept = t.g.op(Op::BitwiseAnd, tu, &[old, mask]);
            let v = t.g.op(Op::BitwiseOr, tu, &[kept, value]);
            t.g.store(ptr, v);
            Ok(())
        })?;
        Ok(Some(Vec::new()))
    }

    /// `ds_read_u16`: the 16-bit field the byte address names, zero-extended.
    fn ds_read_u16(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n, class) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(&addr) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("a DS read without its address");
        };
        let addr = self.bits_of(addr);
        let off = self.g.k(i.mem.offset as u32 & 0xffff);
        let byte = self.g.op(Op::IAdd, tu, &[addr, off]);
        let two = self.g.k(2);
        let word = self.g.op(Op::ShiftRightLogical, tu, &[byte, two]);
        let nn = self.g.k(n);
        let inside = self.g.op(Op::ULessThan, tb, &[word, nn]);
        let zero = self.g.k(0);
        let safe = self.g.select(inside, word, zero);
        let p = self.g.t_ptr(class, tu);
        let ptr = self.g.op(Op::AccessChain, p, &[var, safe]);
        let v = self.g.load(tu, ptr);
        let v = self.g.select(inside, v, zero);
        // the half: bit 1 of the byte address, or the high half for `_d16_hi`
        let sh = if name.ends_with("_d16_hi") {
            self.g.k(16)
        } else {
            let bit = self.g.op(Op::BitwiseAnd, tu, &[byte, two]);
            let one = self.g.k(1);
            self.g.op(Op::ShiftLeftLogical, tu, &[bit, one])
        };
        let half = self.g.op(Op::ShiftRightLogical, tu, &[v, sh]);
        let mask = self.g.k(0xffff);
        let half = self.g.op(Op::BitwiseAnd, tu, &[half, mask]);
        Ok(Some(vec![self.lane_result(c, 0, half)]))
    }

    /// `ds_swizzle_b32`: the LDS read address comes from the lane the swizzle immediate picks
    /// (`((lane & and) | or) ^ xor`, or a quad permutation), a subgroup shuffle of the address.
    fn ds_swizzle(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        if i.mem.gds {
            return refuse("ds_swizzle_b32 on GDS");
        }
        let (var, n, class) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(&addr) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("ds_swizzle_b32 without its address");
        };
        let addr = self.bits_of(addr);
        let imm = (i.mem.offset as u32) & 0xffff;
        let lane = <Gen as super::super::alu::Backend>::lane_id(&mut self.g);
        let (and_mask, or_mask, xor_mask) = (imm & 0x1f, imm >> 5 & 0x1f, imm >> 10 & 0x1f);
        let sw = if imm & 0x8000 != 0 {
            // a per-quad permutation of the low two lane bits
            let (zero, one, three) = (self.g.k(0), self.g.k(1), self.g.k(3));
            let low = self.g.op(Op::BitwiseAnd, tu, &[lane, three]);
            let sh = self.g.op(Op::ShiftLeftLogical, tu, &[low, one]);
            let all = self.g.k(imm);
            let shifted = self.g.op(Op::ShiftRightLogical, tu, &[all, sh]);
            let picked = self.g.op(Op::BitwiseAnd, tu, &[shifted, three]);
            let not_three = self.g.k(!3u32);
            let base = self.g.op(Op::BitwiseAnd, tu, &[lane, not_three]);
            let _ = zero;
            self.g.op(Op::BitwiseOr, tu, &[base, picked])
        } else {
            let (and_k, or_k, xor_k) = (self.g.k(and_mask), self.g.k(or_mask), self.g.k(xor_mask));
            let a = self.g.op(Op::BitwiseAnd, tu, &[lane, and_k]);
            let a = self.g.op(Op::BitwiseOr, tu, &[a, or_k]);
            self.g.op(Op::BitwiseXor, tu, &[a, xor_k])
        };
        let addr = self.g.shuffle(addr, sw);
        let two = self.g.k(2);
        let word = self.g.op(Op::ShiftRightLogical, tu, &[addr, two]);
        let nn = self.g.k(n);
        let inside = self.g.op(Op::ULessThan, tb, &[word, nn]);
        let zero = self.g.k(0);
        let safe = self.g.select(inside, word, zero);
        let p = self.g.t_ptr(class, tu);
        let ptr = self.g.op(Op::AccessChain, p, &[var, safe]);
        let v = self.g.load(tu, ptr);
        let v = self.g.select(inside, v, zero);
        Ok(Some(vec![self.lane_result(c, 0, v)]))
    }

    /// `ds_add_u32`, `ds_max_u32`, ...: an atomic on a workgroup-memory dword.
    fn ds_atomic(&mut self, c: &Ctx<Gen>, rest: &str) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        // the `_rtn` forms return the old value (a destination), the plain ones write nothing
        let rest = rest.replace("_rtn", "");
        let (spirv_op, operand) = match rest.as_str() {
            "add_u32" => (Op::AtomicIAdd, true),
            "wrxchg_b32" => (Op::AtomicExchange, true),
            "wrxchg2_b32" => (Op::AtomicExchange, true),
            "sub_u32" => (Op::AtomicISub, true),
            "min_i32" => (Op::AtomicSMin, true),
            "min_u32" => (Op::AtomicUMin, true),
            "max_i32" => (Op::AtomicSMax, true),
            "max_u32" => (Op::AtomicUMax, true),
            "and_b32" => (Op::AtomicAnd, true),
            "or_b32" => (Op::AtomicOr, true),
            "xor_b32" => (Op::AtomicXor, true),
            "inc_u32" => (Op::AtomicIIncrement, false),
            "dec_u32" => (Op::AtomicIDecrement, false),
            _ => return refuse(name),
        };
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n, class) = self.lds()?;
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(&addr) = c.srcs.first().and_then(|s| s.first()) else {
            return bad("a DS atomic without its address");
        };
        let addr = self.bits_of(addr);
        let off = self.g.k(i.mem.offset as u32 & 0xffff);
        let addr = self.g.op(Op::IAdd, tu, &[addr, off]);
        let two = self.g.k(2);
        let word = self.g.op(Op::ShiftRightLogical, tu, &[addr, two]);
        let nn = self.g.k(n);
        let inside = self.g.op(Op::ULessThan, tb, &[word, nn]);
        let zero = self.g.k(0);
        let safe = self.g.select(inside, word, zero);
        let p = self.g.t_ptr(class, tu);
        let ptr = self.g.op(Op::AccessChain, p, &[var, safe]);
        let scope = self.g.k(2);
        let relaxed = self.g.k(0);
        let old = if operand {
            let Some(&v) = c.srcs.get(1).and_then(|s| s.first()) else {
                return bad("a DS atomic without its value");
            };
            let v = self.bits_of(v);
            self.g.op(spirv_op, tu, &[ptr, scope, relaxed, v])
        } else {
            self.g.op(spirv_op, tu, &[ptr, scope, relaxed])
        };
        if c.inst.dsts.is_empty() {
            // like the buffer atomics, the old value is a result only with glc
            return Ok(Some(Vec::new()));
        }
        let old = self.g.select(inside, old, zero);
        Ok(Some(vec![self.lane_result(c, 0, old)]))
    }

    fn ds(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let name = i.name();
        let Some(rest) = name.strip_prefix("ds_") else {
            return Ok(None);
        };
        if rest == "swizzle_b32" {
            return self.ds_swizzle(c);
        }
        // before the atomic prefix list: it matches "cmpst_" too
        if rest.starts_with("cmpst") {
            return self.ds_cmpst(c, rest);
        }
        if [
            "add_", "sub_", "min_", "max_", "and_", "or_", "xor_", "inc_", "dec_", "cmpst_",
            "wrxchg",
        ]
        .iter()
        .any(|p| rest.starts_with(p))
        {
            return self.ds_atomic(c, rest);
        }
        let (read, rest) = match (rest.strip_prefix("read"), rest.strip_prefix("write")) {
            (Some(r), _) => (true, r),
            (_, Some(r)) => (false, r),
            _ => return Ok(None),
        };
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
            _ if !read && rest.starts_with("_b16") => {
                return self.ds_write_b16(c);
            }
            _ if read && rest.starts_with("_u16") => {
                return self.ds_read_u16(c);
            }
            "_b16" | "_u16" => return refuse(name),
            _ => return Ok(None),
        };
        if i.mem.gds {
            return refuse(&format!("{name} on GDS"));
        }
        let (var, n, class) = self.lds()?;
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
        let p = self.g.t_ptr(class, tu);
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

    /// `v_movreld_b32 v[index], src0`: a write to the VGPR the lane's index names. The IR turns
    /// it into one conditional write per VGPR, so this instruction writes its destination when
    /// the lane's index selects it.
    pub(super) fn movreld(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let tb = self.g.t_bool();
        let k = match c.inst.dsts.first().map(|d| d.0) {
            Some(crate::shader::ir::Reg::V(n)) => u32::from(n),
            _ => return bad("a v_movreld_b32 without a VGPR destination"),
        };
        let get = |i: usize| c.srcs.get(i).and_then(|s| s.first()).copied();
        let (Some(Opd::V(index)), Some(Opd::V(value)), Some(Opd::V(old))) =
            (get(0), get(1), get(2))
        else {
            return bad("a v_movreld_b32 without its index, value and old value");
        };
        let base = Self::field_reg(c, true).unwrap_or(0);
        let Some(rel) = u16::try_from(k).ok().and_then(|k| k.checked_sub(base)) else {
            return bad("a v_movreld_b32 destination below its base register");
        };
        let kk = self.g.k(u32::from(rel));
        let eq = self.g.op(Op::IEqual, tb, &[index, kk]);
        let cond = match c.active {
            Some(a) => self.and(eq, Some(a)),
            None => eq,
        };
        Ok(Some(vec![Opd::V(self.g.select(cond, value, old))]))
    }

    /// `s_sendmsg`: the one message a Vulkan translation needs is the mesh stage's allocation
    /// request (`MSG_GS_ALLOC_REQ`, M0 = `primitives << 12 | vertices`), which becomes
    /// `OpSetMeshOutputsEXT`. Every other message (interrupts, waitcodes) has no host meaning
    /// and is dropped.
    pub(super) fn sendmsg(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let i = &c.inst.instr;
        let Some(k) = i.info.slots.iter().position(|s| matches!(s, Slot::Sendmsg)) else {
            return Ok(Some(Vec::new()));
        };
        let Some(Operand::Imm(raw)) = i.operands.get(k).copied() else {
            return Ok(Some(Vec::new()));
        };
        // the message id is the immediate's low nibble; 9 is MSG_GS_ALLOC_REQ
        if raw & 0xf != 9 || !matches!(self.io(), StageIo::Mesh(_)) {
            return Ok(Some(Vec::new()));
        }
        let Some((_, m0)) = c.imps.iter().find(|(r, _)| *r == Reg::M0).copied() else {
            return bad("a mesh allocation request without its M0");
        };
        let Opd::V(m0) = m0 else {
            return bad("a mesh allocation request whose M0 is not a dword");
        };
        let tu = self.g.t_u32();
        let k12 = self.g.k(12);
        let (mask_v, mask_p) = (self.g.k(0x3ff), self.g.k(0x7ff));
        let v = self.g.op(Op::BitwiseAnd, tu, &[m0, mask_v]);
        let p = self.g.op(Op::ShiftRightLogical, tu, &[m0, k12]);
        let p = self.g.op(Op::BitwiseAnd, tu, &[p, mask_p]);
        // the counts must stay inside what the pipeline declares (a dispatch of more mesh
        // output slots than the execution modes give is undefined, and a driver's mesh path
        // may fault on it)
        let StageIo::Mesh(m) = self.io() else {
            return bad("a mesh allocation request outside the mesh stage");
        };
        let (max_v, max_p) = (
            self.g.k(u32::from(m.max_vertices)),
            self.g.k(u32::from(m.max_primitives)),
        );
        let v = self.g.ext(tu, GL::UMin, &[v, max_v]);
        let p = self.g.ext(tu, GL::UMin, &[p, max_p]);
        self.g.m.capability(Capability::MeshShadingEXT);
        self.g.op0(Op::SetMeshOutputsEXT, &[v, p]);
        Ok(Some(Vec::new()))
    }

    /// `v_movrels_b32 vDst, v[index]`: the VGPR the per-lane index chooses. Every VGPR is a
    /// source (an undefined one was read as zero); a select tree picks the lane's.
    /// The register number of an instruction's field (`VDst` or `Src0`), a constant.
    fn field_reg(c: &Ctx<Gen>, vdst: bool) -> Option<u16> {
        let slots = &c.inst.instr.info.slots;
        let at = slots.iter().position(|s| match s {
            Slot::VDst(_) | Slot::VDstS(_) => vdst,
            Slot::Src0(_) => !vdst,
            _ => false,
        })?;
        match c.inst.instr.operands.get(at) {
            Some(Operand::Reg { code, .. }) => Some(*code),
            _ => None,
        }
    }

    pub(super) fn movrels(&mut self, c: &Ctx<Gen>) -> R<Option<Vec<Opd<Gen>>>> {
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let Some(Opd::V(index)) = c.srcs.first().and_then(|s| s.first()).copied() else {
            return bad("a v_movrels_b32 without its index");
        };
        // the source field names the base VGPR (codes 256.. name V0..)
        let Some(code) = Self::field_reg(c, false).filter(|c| *c >= 256) else {
            return bad("a v_movrels_b32 whose source is not a VGPR base");
        };
        let base = code - 256;
        let mut result: Option<u32> = None;
        for (k, src) in c.srcs.iter().skip(1).enumerate() {
            let Some(Opd::V(value)) = src.first().copied() else {
                continue;
            };
            if k < usize::from(base) {
                continue;
            }
            let rel = self.g.k((k as u16 - base) as u32);
            let eq = self.g.op(Op::IEqual, tb, &[index, rel]);
            result = Some(match result {
                None => value,
                Some(prev) => self.g.select(eq, value, prev),
            });
        }
        let Some(result) = result else {
            return bad("a v_movrels_b32 with no VGPR to choose");
        };
        let _ = tu;
        Ok(Some(vec![self.lane_result(c, 0, result)]))
    }

    /// `s_barrier`: every invocation of the group meets here, so the group's memory is
    /// consistent. Refused outside a compute program and under a per-lane branch.
    pub(super) fn barrier(&mut self) -> R<()> {
        if !matches!(self.io(), StageIo::Compute(_) | StageIo::Mesh(_)) {
            return refuse("s_barrier outside a compute or mesh program");
        }
        if self.lane_ifs > 0 {
            // a per-lane branch cannot hold a group barrier; the merge of the branch is where
            // every invocation is together, and the emitter puts it there
            self.pending_barrier = true;
            return Ok(());
        }
        self.workgroup_barrier();
        Ok(())
    }

    /// `OpControlBarrier` over the whole workgroup (`s_barrier`'s effect).
    pub(super) fn workgroup_barrier(&mut self) {
        // Execution Workgroup, Memory Workgroup, AcquireRelease | WorkgroupMemory
        let (wg, sem) = (self.g.k(2), self.g.k(0x108));
        self.g.op0(Op::ControlBarrier, &[wg, wg, sem]);
    }
}
