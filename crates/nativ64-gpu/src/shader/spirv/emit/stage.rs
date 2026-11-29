//! The real entry points of the vertex and pixel stages (chunk 8, `docs/shaders.md`, Inputs
//! and outputs): the entry registers from the root block and the built-ins, the vertex fetch
//! call as `Input` variables, `v_interp` raised to `Input` variables, exports written to
//! `Output` variables, and the pixel discard as a demote.

use std::collections::{BTreeMap, HashMap};

use spirv::{BuiltIn, Capability, Decoration, ExecutionMode, ExecutionModel, Op, StorageClass};

use super::resource::{self, Res};
use super::{bad, Gen, Opd, SpirvError, Tr, R};
use crate::shader::gfx10::{Enc, Operand, Slot};
use crate::shader::io::{Class, PsAttr, PsVgpr, StageIo, VsAttr};
use crate::shader::ir::{Reg, Src, ValDef};
use crate::shader::spirv::alu::{Backend, Ctx, Unsupported};

/// How a pixel input is interpolated: `(flat, no perspective, centroid, sample)`.
type Mode = (bool, bool, bool, bool);

/// The variables of the entry point, created on first use.
pub(super) struct Stage<'a> {
    io: &'a StageIo,
    /// Every `Input`, `Output` and push constant variable (the entry point's interface).
    vars: Vec<u32>,
    builtins: HashMap<u32, u32>,
    attrs: HashMap<u32, u32>,
    outputs: HashMap<(u32, Class), u32>,
    position: Option<u32>,
    /// The mesh stage's per-vertex position array and per-primitive index array.
    mesh_pos: Option<u32>,
    mesh_prim: Option<u32>,
    clip: Option<u32>,
    depth: Option<u32>,
    stencil: Option<u32>,
    mask_out: Option<u32>,
    interps: BTreeMap<u8, (Mode, u32)>,
    /// The barycentric input variables, by `(no perspective, centroid, sample)`.
    baries: BTreeMap<(bool, bool, bool), u32>,
    /// Memory and resources (chunk 9).
    pub(super) res: Res,
}

impl<'a> Stage<'a> {
    pub(super) fn new(io: &'a StageIo, analysis: resource::Analysis) -> Self {
        Self {
            io,
            vars: Vec::new(),
            builtins: HashMap::new(),
            attrs: HashMap::new(),
            outputs: HashMap::new(),
            position: None,
            mesh_pos: None,
            mesh_prim: None,
            clip: None,
            depth: None,
            stencil: None,
            mask_out: None,
            interps: BTreeMap::new(),
            baries: BTreeMap::new(),
            res: Res::new(analysis),
        }
    }

    pub(super) fn interface(&self) -> Vec<u32> {
        self.vars.clone()
    }

    pub(super) fn model(&self) -> ExecutionModel {
        match self.io {
            StageIo::Vertex(_) => ExecutionModel::Vertex,
            StageIo::Pixel(_) => ExecutionModel::Fragment,
            StageIo::Compute(_) => ExecutionModel::GLCompute,
            StageIo::Mesh(_) => ExecutionModel::MeshEXT,
        }
    }

    pub(super) fn exec_modes(&self, m: &mut super::Module, main: u32) {
        if let StageIo::Compute(c) = self.io {
            m.exec_mode(main, ExecutionMode::LocalSize, &c.group);
        }
        if let StageIo::Mesh(mesh) = self.io {
            let (v, p) = (u32::from(mesh.max_vertices), u32::from(mesh.max_primitives));
            m.exec_mode(
                main,
                ExecutionMode::LocalSize,
                &[u32::from(mesh.group_lanes), 1, 1],
            );
            m.exec_mode(main, ExecutionMode::OutputVertices, &[v]);
            m.exec_mode(main, ExecutionMode::OutputPrimitivesEXT, &[p]);
            match mesh.topology {
                // 1: lines, 2: triangles
                1 => m.exec_mode(main, ExecutionMode::OutputLinesEXT, &[]),
                _ => m.exec_mode(main, ExecutionMode::OutputTrianglesEXT, &[]),
            }
        }
        if matches!(self.io, StageIo::Pixel(_)) {
            m.exec_mode(main, ExecutionMode::OriginUpperLeft, &[]);
            if self.depth.is_some() {
                m.exec_mode(main, ExecutionMode::DepthReplacing, &[]);
            }
            if self.stencil.is_some() {
                m.exec_mode(main, ExecutionMode::StencilRefReplacingEXT, &[]);
            }
        }
    }
}

fn unsupported<T>(op: &str) -> R<T> {
    Err(SpirvError::Unsupported(Unsupported {
        chunk: 8,
        op: op.to_string(),
    }))
}

/// The attribute and channel a VINTRP / VOP3 interpolation names.
fn attr_of(i: &crate::shader::gfx10::Instr) -> Option<(u8, u8)> {
    if i.enc == Enc::Vintrp {
        return Some((i.intrp.attr, i.intrp.chan));
    }
    let k = i.info.slots.iter().position(|s| matches!(s, Slot::Attr))?;
    match i.operands.get(k)? {
        Operand::Imm(v) => Some((*v as u8 & 0x3f, (*v >> 6) as u8 & 3)),
        _ => None,
    }
}

/// The VGPR holding the barycentric coordinate of an interpolation.
fn bary_of(i: &crate::shader::gfx10::Instr) -> Option<u16> {
    if i.enc == Enc::Vintrp {
        return Some(u16::from(i.intrp.vsrc));
    }
    let k = i
        .info
        .slots
        .iter()
        .position(|s| matches!(s, Slot::Src1(_)))?;
    match i.operands.get(k)? {
        Operand::Reg { code, .. } if *code >= 256 => Some(code - 256),
        _ => None,
    }
}

impl<'a> Tr<'a> {
    pub(super) fn st(&mut self) -> &mut Stage<'a> {
        self.stage.as_mut().expect("a stage entry")
    }

    pub(super) fn io(&self) -> &'a StageIo {
        self.stage.as_ref().expect("a stage entry").io
    }

    pub(super) fn t_i32(&mut self) -> u32 {
        self.g.m.global(Op::TypeInt, None, &[32, 1])
    }

    fn scalar(&mut self, c: Class) -> u32 {
        match c {
            Class::Float => self.g.t_f32(),
            Class::Uint => self.g.t_u32(),
            Class::Sint => self.t_i32(),
        }
    }

    pub(super) fn vec4(&mut self, c: Class) -> u32 {
        let t = self.scalar(c);
        self.g.m.global(Op::TypeVector, None, &[t, 4])
    }

    pub(super) fn global(&mut self, class: StorageClass, ty: u32) -> u32 {
        let p = self.g.t_ptr(class, ty);
        let v = self.g.m.global_var(p, class, None);
        self.st().vars.push(v);
        v
    }

    pub(super) fn bits_of(&mut self, o: Opd<Gen>) -> u32 {
        match o {
            Opd::V(v) => v,
            Opd::B(b) => {
                let (one, zero) = (self.g.k(1), self.g.k(0));
                self.g.select(b, one, zero)
            }
        }
    }

    /// The bits of a `class` value, as the register's `u32`.
    fn as_reg_bits(&mut self, c: Class, v: u32) -> u32 {
        match c {
            Class::Uint => v,
            _ => self.g.as_bits(v),
        }
    }

    /// A register's bits as a `class` value.
    fn typed_from_bits(&mut self, c: Class, bits: u32) -> u32 {
        match c {
            Class::Uint => bits,
            Class::Float => self.g.as_f32(bits),
            Class::Sint => {
                let t = self.t_i32();
                self.g.op(Op::Bitcast, t, &[bits])
            }
        }
    }

    fn builtin_in(&mut self, b: BuiltIn, ty: u32) -> u32 {
        if let Some(&v) = self.st().builtins.get(&(b as u32)) {
            return v;
        }
        let v = self.global(StorageClass::Input, ty);
        self.g.m.decorate(v, Decoration::BuiltIn, &[b as u32]);
        self.st().builtins.insert(b as u32, v);
        v
    }

    fn load_builtin(&mut self, b: BuiltIn, ty: u32) -> u32 {
        let v = self.builtin_in(b, ty);
        self.g.load(ty, v)
    }

    /// Whether this invocation's mesh output slot (its thread index) is inside `count` slots:
    /// a group can be wider than the program's declared maxima (128 lanes, 126 primitives), and
    /// writing past the output array is a GPU memory write, not a dropped value.
    fn mesh_output_slot(&mut self, tid: u32, count: u16) -> u32 {
        let tb = self.g.t_bool();
        let k = self.g.k(u32::from(count));
        self.g.op(Op::ULessThan, tb, &[tid, k])
    }

    /// `gl_WorkGroupID.x`: the builtin is a 3-component vector, the dispatch's x the only one a
    /// compute or mesh program counts in.
    fn workgroup_id_x(&mut self) -> u32 {
        let tu = self.g.t_u32();
        let v3 = self.g.m.global(Op::TypeVector, None, &[tu, 3]);
        let v = self.builtin_in(BuiltIn::WorkgroupId, v3);
        let all = self.g.load(v3, v);
        // the component index is a literal, not an id
        self.g.op(Op::CompositeExtract, tu, &[all, 0])
    }

    /// The value of an entry register, as a `Src` the program reads.
    /// The console lane index of this invocation: `LocalInvocationIndex` modulo the wave size
    /// in compute (0 in the probe). A vertex or pixel invocation cannot tell it: `None`.
    pub(super) fn lane_index(&mut self, wave32: bool) -> R<Option<u32>> {
        let tu = self.g.t_u32();
        match self.stage.as_ref().map(|s| s.io) {
            None => Ok(Some(self.g.k(0))),
            Some(StageIo::Compute(_)) | Some(StageIo::Mesh(_)) => {
                let i = self.load_builtin(BuiltIn::LocalInvocationIndex, tu);
                let mask = self.g.k(if wave32 { 31 } else { 63 });
                Ok(Some(self.g.op(Op::BitwiseAnd, tu, &[i, mask])))
            }
            // a vertex or pixel program has no workgroup: its lane is the subgroup's lane
            // (the console's upper wave64 half has no hardware lanes there)
            Some(_) => Ok(Some(super::alu::Backend::lane_id(&mut self.g))),
        }
    }

    pub(super) fn begin_stage(&mut self) -> R<()> {
        let io = self.io();
        let tu = self.g.t_u32();
        self.check_barycentrics()?;
        // the root block's address is read once, in the entry block, where it dominates
        // every use
        let root = self.root_pointer();
        self.st().res.root = Some(root);
        let args = self.f.args.clone();
        for (reg, val) in args {
            let v = match reg {
                Reg::ExecLo | Reg::ExecHi => Opd::B(self.g.kb(true)),
                Reg::VccLo | Reg::VccHi | Reg::M0 | Reg::Scc | Reg::T(_) => Opd::V(self.g.k(0)),
                Reg::S(n) if io.user().contains(&n) => {
                    if n >= 32 {
                        return unsupported(&format!("user data s{n}"));
                    }
                    Opd::V(self.user_dword(root, u32::from(n)))
                }
                Reg::S(n) if matches!(io, StageIo::Compute(_)) => {
                    let StageIo::Compute(c) = io else {
                        unreachable!()
                    };
                    let Some(&(_, axis)) = c.group_ids.iter().find(|(s, _)| *s == n) else {
                        return unsupported(&format!("entry {reg}"));
                    };
                    let v3 = self.g.m.global(Op::TypeVector, None, &[tu, 3]);
                    let id = self.load_builtin(BuiltIn::WorkgroupId, v3);
                    Opd::V(self.g.op(Op::CompositeExtract, tu, &[id, u32::from(axis)]))
                }
                Reg::S(n) if matches!(io, StageIo::Mesh(_)) => {
                    // the NGG primitive shader's entry state as the working recompiler
                    // (xcl's `mesh_init`) sets it: the wave index in the group goes to
                    // s3[27:24], every other system SGPR is zero (the shader's allocation
                    // counts come from its own `GS_ALLOC_REQ` path)
                    let v = match n {
                        3 => {
                            let tu = self.g.t_u32();
                            let wave = self.mesh_wave_index();
                            let k24 = self.g.k(24);
                            self.g.op(Op::ShiftLeftLogical, tu, &[wave, k24])
                        }
                        0..=7 => 0,
                        _ => return unsupported(&format!("entry {reg}")),
                    };
                    Opd::V(self.g.k(v))
                }
                Reg::S(n) => {
                    // below the user SGPRs: the VS fetch routine's address (s4, s5); above:
                    // the PS primitive mask and ordered-section id, only read for m0
                    let ok = match io {
                        StageIo::Vertex(_) => n == 4 || n == 5,
                        StageIo::Pixel(p) => n >= p.user.end && n < p.user.end + 2,
                        StageIo::Compute(_) | StageIo::Mesh(_) => false,
                    };
                    if !ok {
                        return unsupported(&format!("entry {reg}"));
                    }
                    Opd::V(self.g.k(0))
                }
                Reg::V(n) => Opd::V(self.entry_vgpr(n)?),
                Reg::Null => return bad("a null entry register"),
            };
            self.write(reg, val, v)?;
        }
        Ok(())
    }

    /// A pointer to the root block, from the push constant that holds its address.
    fn root_pointer(&mut self) -> u32 {
        self.g.m.capability(Capability::Int64);
        let t64 = self.g.m.global(Op::TypeInt, None, &[64, 0]);
        let pc = self.g.m.global(Op::TypeStruct, None, &[t64]);
        self.g.m.decorate(pc, Decoration::Block, &[]);
        self.g.m.member_decorate(pc, 0, Decoration::Offset, &[0]);
        let var = self.global(StorageClass::PushConstant, pc);
        let tu = self.g.t_u32();
        let n = self.g.k(32);
        let arr = self.g.m.global(Op::TypeArray, None, &[tu, n]);
        self.g.m.decorate(arr, Decoration::ArrayStride, &[4]);
        let arr64 = self.g.m.global(Op::TypeArray, None, &[t64, n]);
        self.g.m.decorate(arr64, Decoration::ArrayStride, &[8]);
        // user_data[32], table_base[32], view_table, mem_lo, mem_hi
        let root = self
            .g
            .m
            .global(Op::TypeStruct, None, &[arr, arr64, t64, t64, t64]);
        self.g.m.decorate(root, Decoration::Block, &[]);
        self.g.m.member_decorate(root, 0, Decoration::Offset, &[0]);
        self.g
            .m
            .member_decorate(root, 1, Decoration::Offset, &[128]);
        self.g
            .m
            .member_decorate(root, 2, Decoration::Offset, &[384]);
        self.g
            .m
            .member_decorate(root, 3, Decoration::Offset, &[392]);
        self.g
            .m
            .member_decorate(root, 4, Decoration::Offset, &[400]);
        self.g.m.name(root, "RootBlock");
        let pp = self.g.t_ptr(StorageClass::PushConstant, t64);
        let zero = self.g.k(0);
        let a = self.g.op(Op::AccessChain, pp, &[var, zero]);
        let addr = self.g.load(t64, a);
        let pr = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, root);
        self.g.op(Op::ConvertUToPtr, pr, &[addr])
    }

    /// The console wave the invocation is in, within its mesh workgroup (the thread index
    /// divided by the 64-lane wave).
    fn mesh_wave_index(&mut self) -> u32 {
        let tu = self.g.t_u32();
        let tid = self.load_builtin(BuiltIn::LocalInvocationIndex, tu);
        let k6 = self.g.k(6);
        self.g.op(Op::ShiftRightLogical, tu, &[tid, k6])
    }

    /// `user_data[n]` of the root block.
    pub(super) fn user_dword(&mut self, root: u32, n: u32) -> u32 {
        let tu = self.g.t_u32();
        let p = self.g.t_ptr(StorageClass::PhysicalStorageBuffer, tu);
        let (zero, k) = (self.g.k(0), self.g.k(n));
        let a = self.g.op(Op::AccessChain, p, &[root, zero, k]);
        // MemoryAccess Aligned, 4
        self.g.op(Op::Load, tu, &[a, 2, 4])
    }

    fn entry_vgpr(&mut self, n: u16) -> R<u32> {
        let tu = self.g.t_u32();
        match self.io() {
            StageIo::Vertex(_) => {
                self.g.m.capability(Capability::DrawParameters);
                let (id, base) = match n {
                    0 => (BuiltIn::VertexIndex, BuiltIn::BaseVertex),
                    3 => (BuiltIn::InstanceIndex, BuiltIn::BaseInstance),
                    // the primitive id is not a vertex-stage value
                    2 => return Ok(self.g.k(0)),
                    _ => return unsupported(&format!("entry v{n}")),
                };
                let (a, b) = (self.load_builtin(id, tu), self.load_builtin(base, tu));
                Ok(self.g.op(Op::ISub, tu, &[a, b]))
            }
            StageIo::Mesh(m) => {
                // v5 = group * threads + thread: the console's global thread id, which the
                // program uses as its output index
                if n != 5 {
                    return unsupported(&format!("entry v{n}"));
                }
                let gid = self.workgroup_id_x();
                let tid = self.load_builtin(BuiltIn::LocalInvocationIndex, tu);
                let kt = self.g.k(u32::from(m.group_lanes));
                let base = self.g.op(Op::IMul, tu, &[gid, kt]);
                Ok(self.g.op(Op::IAdd, tu, &[base, tid]))
            }
            StageIo::Compute(c) => {
                if n >= c.thread_ids {
                    return unsupported(&format!("entry v{n}"));
                }
                let v3 = self.g.m.global(Op::TypeVector, None, &[tu, 3]);
                let id = self.load_builtin(BuiltIn::LocalInvocationId, v3);
                Ok(self.g.op(Op::CompositeExtract, tu, &[id, u32::from(n)]))
            }
            StageIo::Pixel(p) => match p.vgprs.get(&n).copied() {
                Some(PsVgpr::Bary {
                    linear,
                    centroid,
                    sample,
                    pair,
                }) => self.bary_value((linear, centroid, sample), pair),
                Some(PsVgpr::Pos(c)) => {
                    let tf = self.g.t_f32();
                    let v4 = self.vec4(Class::Float);
                    let pos = self.load_builtin(BuiltIn::FragCoord, v4);
                    let x = self.g.op(Op::CompositeExtract, tf, &[pos, u32::from(c)]);
                    Ok(self.g.as_bits(x))
                }
                Some(PsVgpr::FrontFace) => {
                    // nonzero when front facing
                    let tb = self.g.t_bool();
                    let ff = self.load_builtin(BuiltIn::FrontFacing, tb);
                    let (all, zero) = (self.g.k(u32::MAX), self.g.k(0));
                    Ok(self.g.select(ff, all, zero))
                }
                Some(PsVgpr::Ancillary) => {
                    // the sample id sits in bits 8-11
                    self.g.m.capability(Capability::SampleRateShading);
                    let id = self.load_builtin(BuiltIn::SampleId, tu);
                    let eight = self.g.k(8);
                    Ok(self.g.op(Op::ShiftLeftLogical, tu, &[id, eight]))
                }
                Some(PsVgpr::Coverage) => {
                    let one = self.g.k(1);
                    let arr = self.g.m.global(Op::TypeArray, None, &[tu, one]);
                    let ptr = self.builtin_in(BuiltIn::SampleMask, arr);
                    let pu = self.g.t_ptr(StorageClass::Input, tu);
                    let zero = self.g.k(0);
                    let a = self.g.op(Op::AccessChain, pu, &[ptr, zero]);
                    Ok(self.g.load(tu, a))
                }
                Some(PsVgpr::Other(what)) => unsupported(&format!("entry v{n} ({what})")),
                None => unsupported(&format!("entry v{n}")),
            },
        }
    }

    /// The VGPR whose entry value `v` is: the entry value itself, or a phi that only merges it.
    fn entry_root(&self, v: crate::shader::ir::Val) -> Option<u16> {
        let mut seen = vec![v];
        let mut at = 0;
        let mut root = None;
        while at < seen.len() {
            let info = &self.f.vals[seen[at].0 as usize];
            at += 1;
            let Reg::V(n) = info.reg else {
                return None;
            };
            match info.def {
                ValDef::Arg => {
                    if root.is_some_and(|r| r != n) {
                        return None;
                    }
                    root = Some(n);
                }
                ValDef::Phi { block, index } => {
                    for (_, s) in &self.f.blocks[block].phis[index].args {
                        match s {
                            Src::Val(u) if !seen.contains(u) => seen.push(*u),
                            Src::Val(_) => {}
                            _ => return None,
                        }
                    }
                }
                ValDef::Inst { .. } => return None,
            }
        }
        root
    }

    /// A barycentric VGPR read other than by `v_interp` is an error (`docs/shaders.md`).
    fn check_barycentrics(&self) -> R<()> {
        let StageIo::Pixel(p) = self.io() else {
            return Ok(());
        };
        let bary = |s: &Src| match s {
            Src::Val(v) => self
                .entry_root(*v)
                .is_some_and(|n| matches!(p.vgprs.get(&n), Some(PsVgpr::Bary { .. }))),
            _ => false,
        };
        for blk in &self.f.blocks {
            for i in &blk.insts {
                if i.instr.name().starts_with("v_interp") {
                    continue;
                }
                // the implicit VGPR reads are the old values of the written registers
                let imps = i.imps.iter().filter(|(r, _)| !matches!(r, Reg::V(_)));
                let srcs = i.srcs.iter().flatten().chain(imps.map(|(_, s)| s));
                if srcs.into_iter().any(bary) && std::env::var_os("NATIV64_BARY_DEBUG").is_some() {
                    eprintln!("barycentric read by {}", i.instr.name());
                }
            }
        }
        Ok(())
    }

    /// The branch of a pixel discard no longer leaves: the lane is demoted and runs on.
    pub(super) fn demote_cond(&mut self, b: usize) -> Option<u32> {
        self.stage.as_ref()?;
        let d = self.s.demotes.iter().find(|d| d.branch == b)?;
        let crate::shader::ir::Term::Branch { taken, .. } = self.f.blocks[b].term else {
            return None;
        };
        Some(self.g.kb(d.exit != taken))
    }

    /// The instructions this stage translates itself: `None` leaves them to the ALU table.
    pub(super) fn stage_exec(
        &mut self,
        c: &Ctx<Gen>,
        b: usize,
        k: usize,
    ) -> R<Option<Vec<Opd<Gen>>>> {
        if self.stage.is_none() {
            return Ok(None);
        }
        if self.s.demotes.iter().any(|d| d.block == b && d.inst == k) {
            self.demote(c)?;
        }
        let i = &c.inst.instr;
        let name = i.name();
        if name == "s_barrier" {
            return self.barrier().map(|()| Some(Vec::new()));
        }
        if name.starts_with("s_sendmsg") {
            return self.sendmsg(c);
        }
        if name == "v_movrels_b32" {
            return self.movrels(c);
        }
        if name == "v_movreld_b32" {
            return self.movreld(c);
        }
        if name == "s_swappc_b64" {
            return self.fetch(c).map(Some);
        }
        if i.enc == Enc::Exp {
            self.export(c)?;
            return Ok(Some(Vec::new()));
        }
        if name.starts_with("v_interp") {
            return self.interp(c).map(|v| Some(vec![v]));
        }
        // lane exchange: `v_readlane_b32` reads another lane's register, `v_writelane_b32`
        // writes one lane's register (the others keep theirs)
        if name == "v_readlane_b32" || name == "v_writelane_b32" {
            return self.lane_exchange(c).map(Some);
        }
        if name.starts_with("v_permlane16") || name.starts_with("v_permlanex16") {
            return self.permlane(c).map(Some);
        }
        if name.starts_with("ds_bpermute") {
            return self.ds_bpermute(c).map(Some);
        }
        self.resource_exec(c, b, k)
    }

    /// `ds_bpermute_b32`: the LDS scratch is implicit - each lane's data lands at its own
    /// dword, and the lane reads the one the byte address names (a subgroup shuffle).
    fn ds_bpermute(&mut self, c: &Ctx<Gen>) -> R<Vec<Opd<Gen>>> {
        let (Some(addr), Some(data)) = (
            c.srcs.first().and_then(|s| s.first()).copied(),
            c.srcs.get(1).and_then(|s| s.first()).copied(),
        ) else {
            return bad("a ds_bpermute without its operands");
        };
        let tu = self.g.t_u32();
        let addr = self.plain(addr)?;
        let data = self.plain(data)?;
        let two = self.g.k(2);
        let lane = self.g.op(Op::ShiftRightLogical, tu, &[addr, two]);
        // the console wave's lanes, wraparound included (a wave32 program stays in one subgroup)
        let mask = self.g.k(if self.f.wave32 { 31 } else { 63 });
        let lane = self.g.op(Op::BitwiseAnd, tu, &[lane, mask]);
        Ok(vec![Opd::V(self.g.shuffle(data, lane))])
    }

    /// `v_permlane16_b32` / `v_permlanex16_b32`: each lane takes its value from the lane the
    /// 64-bit selector (`{src2, src1}`, four bits per lane position) names in its 16-lane row
    /// (`permlane16`) or in the other row of its 32-lane group (`permlanex16`).
    fn permlane(&mut self, c: &Ctx<Gen>) -> R<Vec<Opd<Gen>>> {
        let name = c.inst.instr.name();
        let (Some(val), Some(s1), Some(s2)) = (
            c.srcs.first().and_then(|s| s.first()).copied(),
            c.srcs.get(1).and_then(|s| s.first()).copied(),
            c.srcs.get(2).and_then(|s| s.first()).copied(),
        ) else {
            return bad("a permlane without its operands");
        };
        let tu = self.g.t_u32();
        let tb = self.g.t_bool();
        let (zero, one, two, four, fifteen, sixteen, thirty_two, not15, not31) = (
            self.g.k(0),
            self.g.k(1),
            self.g.k(2),
            self.g.k(4),
            self.g.k(15),
            self.g.k(16),
            self.g.k(32),
            self.g.k(!15u32),
            self.g.k(!31u32),
        );
        let val = self.plain(val)?;
        let (s1, s2) = (self.plain(s1)?, self.plain(s2)?);
        let lane = <Gen as super::alu::Backend>::lane_id(&mut self.g);
        // the lane position (0-15) picks the selector's byte
        let pos = self.g.op(Op::BitwiseAnd, tu, &[lane, fifteen]);
        let sh = self.g.op(Op::ShiftLeftLogical, tu, &[pos, two]);
        let too_far = self.g.op(Op::UGreaterThanEqual, tb, &[sh, thirty_two]);
        let sh_lo = self.g.select(too_far, zero, sh);
        let rel = self.g.op(Op::ISub, tu, &[sh, thirty_two]);
        let sh_hi = self.g.select(too_far, rel, zero);
        let a = self.g.op(Op::ShiftRightLogical, tu, &[s1, sh_lo]);
        let b = self.g.op(Op::ShiftRightLogical, tu, &[s2, sh_hi]);
        let pick = self.g.select(too_far, b, a);
        let sel = self.g.op(Op::BitwiseAnd, tu, &[pick, fifteen]);
        // the row: this one, or the other of the 32-lane group
        let row = if name.starts_with("v_permlanex16") {
            let bit = self.g.op(Op::BitwiseAnd, tu, &[lane, sixteen]);
            let flipped = self.g.op(Op::BitwiseXor, tu, &[bit, sixteen]);
            let base = self.g.op(Op::BitwiseAnd, tu, &[lane, not31]);
            let r = self.g.op(Op::BitwiseOr, tu, &[base, flipped]);
            self.g.op(Op::BitwiseAnd, tu, &[r, not15])
        } else {
            self.g.op(Op::BitwiseAnd, tu, &[lane, not15])
        };
        let src_lane = self.g.op(Op::BitwiseOr, tu, &[row, sel]);
        let _ = (one, four);
        Ok(vec![Opd::V(self.g.shuffle(val, src_lane))])
    }

    /// A source value as a number (a mask becomes its lane's zero or one).
    fn plain(&mut self, o: Opd<Gen>) -> R<u32> {
        Ok(match o {
            Opd::V(v) => v,
            Opd::B(b) => {
                let (one, zero) = (self.g.k(1), self.g.k(0));
                self.g.select(b, one, zero)
            }
        })
    }

    /// `v_readlane_b32` / `v_writelane_b32`: one lane's value moved to (or from) the lane the
    /// scalar selector names.
    fn lane_exchange(&mut self, c: &Ctx<Gen>) -> R<Vec<Opd<Gen>>> {
        let name = c.inst.instr.name();
        let value = c.srcs.first().and_then(|s| s.first()).copied();
        let lane = c.srcs.get(1).and_then(|s| s.first()).copied();
        let (Some(value), Some(lane)) = (value, lane) else {
            return bad("a lane exchange without its operand");
        };
        let tu = self.g.t_u32();
        let (one, zero) = (self.g.k(1), self.g.k(0));
        let value = match value {
            Opd::V(v) => v,
            Opd::B(b) => self.g.select(b, one, zero),
        };
        let lane = match lane {
            Opd::V(v) => v,
            Opd::B(b) => self.g.select(b, one, zero),
        };
        if name == "v_readlane_b32" {
            let v = self.g.shuffle(value, lane);
            return Ok(vec![Opd::V(v)]);
        }
        let (reg, _) = c.inst.dsts[0];
        let var = self.var(reg, false)?;
        let old = self.g.load(tu, var);
        let me = <Gen as super::alu::Backend>::lane_id(&mut self.g);
        let tb = self.g.t_bool();
        let is = self.g.op(Op::IEqual, tb, &[me, lane]);
        let v = self.g.select(is, value, old);
        Ok(vec![Opd::V(v)])
    }

    /// `s_andn2 live, live, exec`: the lanes in EXEC are killed. They become helper lanes.
    fn demote(&mut self, c: &Ctx<Gen>) -> R<()> {
        let Some(&e) = c.srcs.get(1).and_then(|s| s.first()) else {
            return bad("a discard without its EXEC operand");
        };
        let tb = self.g.t_bool();
        let kill = match e {
            Opd::B(b) => b,
            Opd::V(v) => {
                let z = self.g.k(0);
                self.g.op(Op::INotEqual, tb, &[v, z])
            }
        };
        self.g.m.capability(Capability::DemoteToHelperInvocation);
        self.g.m.extension("SPV_EXT_demote_to_helper_invocation");
        self.guarded(Some(kill), |t| {
            t.g.op0(Op::DemoteToHelperInvocation, &[]);
            Ok(())
        })
    }

    /// Runs `body` in the invocations where `cond` holds (all of them for `None`).
    pub(super) fn guarded(
        &mut self,
        cond: Option<u32>,
        body: impl FnOnce(&mut Self) -> R<()>,
    ) -> R<()> {
        let Some(c) = cond else {
            return body(self);
        };
        let (then, merge) = (self.g.m.id(), self.g.m.id());
        self.g.op0(Op::SelectionMerge, &[merge, 0]);
        self.g.term(Op::BranchConditional, &[c, then, merge]);
        self.g.label(then);
        body(self)?;
        self.g.branch(merge);
        self.g.label(merge);
        Ok(())
    }

    // -----------------------------------------------------------------------------------
    // Vertex input

    fn attr_var(&mut self, a: &VsAttr) -> u32 {
        if let Some(&v) = self.st().attrs.get(&a.location) {
            return v;
        }
        let ty = self.vec4(a.class);
        let v = self.global(StorageClass::Input, ty);
        self.g.m.decorate(v, Decoration::Location, &[a.location]);
        self.st().attrs.insert(a.location, v);
        v
    }

    /// The fetch call: the attribute VGPRs come from the vertex inputs, the return address
    /// registers are written with 0.
    fn fetch(&mut self, c: &Ctx<Gen>) -> R<Vec<Opd<Gen>>> {
        let StageIo::Vertex(vs) = self.io() else {
            return unsupported("s_swappc_b64");
        };
        let mut out = Vec::new();
        for (reg, _) in &c.inst.dsts {
            let Reg::V(n) = *reg else {
                out.push(Opd::V(self.g.k(0)));
                continue;
            };
            let hit = vs.attrs.iter().find_map(|a| {
                (0..4u16)
                    .find(|ch| a.mask >> ch & 1 != 0 && a.first_vgpr + ch == n)
                    .map(|ch| (a, ch))
            });
            let Some((a, ch)) = hit else {
                return bad("a fetched VGPR no vertex input names");
            };
            let var = self.attr_var(a);
            let v4 = self.vec4(a.class);
            let all = self.g.load(v4, var);
            let t = self.scalar(a.class);
            let x = self.g.op(Op::CompositeExtract, t, &[all, u32::from(ch)]);
            let bits = self.as_reg_bits(a.class, x);
            out.push(Opd::V(bits));
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------------------
    // Pixel input

    /// The value of channel `chan` of a pixel input read in `mode`.
    fn attr_value(&mut self, attr: u8, a: &PsAttr, mode: Mode, chan: u8) -> R<u32> {
        let Some(loc) = a.location else {
            // no vertex output feeds it: the stage data's default (0,0,0,0 / 0,0,0,1 /
            // 1,1,1,0 / 1,1,1,1)
            let one = match a.default & 3 {
                0 => false,
                1 => chan == 3,
                2 => chan != 3,
                _ => true,
            };
            return Ok(self.g.k(if one { 0x3f80_0000 } else { 0 }));
        };
        let var = match self.st().interps.get(&attr) {
            Some(&(m, v)) if m == mode => v,
            Some(_) => return unsupported("an attribute interpolated in two ways"),
            None => {
                let ty = self.vec4(Class::Float);
                let v = self.global(StorageClass::Input, ty);
                self.g.m.decorate(v, Decoration::Location, &[loc]);
                let (flat, linear, centroid, sample) = mode;
                if flat {
                    self.g.m.decorate(v, Decoration::Flat, &[]);
                } else {
                    if linear {
                        self.g.m.decorate(v, Decoration::NoPerspective, &[]);
                    }
                    if centroid {
                        self.g.m.decorate(v, Decoration::Centroid, &[]);
                    }
                    if sample {
                        self.g.m.capability(Capability::SampleRateShading);
                        self.g.m.decorate(v, Decoration::Sample, &[]);
                    }
                }
                self.st().interps.insert(attr, (mode, v));
                v
            }
        };
        let (tf, v4) = (self.g.t_f32(), self.vec4(Class::Float));
        let all = self.g.load(v4, var);
        let x = self.g.op(Op::CompositeExtract, tf, &[all, u32::from(chan)]);
        Ok(self.g.as_bits(x))
    }

    /// The console's barycentric coordinate `pair` (0 = i, 1 = j) as the hardware gives it: the
    /// `BaryCoordKHR` (`BaryCoordNoPerspKHR` for the linear modes) builtin of the fragment
    /// stage. Component x of the builtin is vertex 0's weight, so i and j are its y and z.
    fn bary_value(&mut self, mode: (bool, bool, bool), pair: u8) -> R<u32> {
        let (linear, centroid, sample) = mode;
        let var = match self.st().baries.get(&mode) {
            Some(&v) => v,
            None => {
                self.g
                    .m
                    .extra_capability(5284, "SPV_KHR_fragment_shader_barycentric");
                let tf0 = self.g.t_f32();
                let ty = self.g.m.global(Op::TypeVector, None, &[tf0, 3]);
                let v = self.global(StorageClass::Input, ty);
                let builtin = if linear {
                    BuiltIn::BaryCoordNoPerspKHR
                } else {
                    BuiltIn::BaryCoordKHR
                };
                self.g.m.decorate(v, Decoration::BuiltIn, &[builtin as u32]);
                if centroid {
                    self.g.m.decorate(v, Decoration::Centroid, &[]);
                }
                if sample {
                    self.g.m.decorate(v, Decoration::Sample, &[]);
                }
                self.st().baries.insert(mode, v);
                v
            }
        };
        let tf1 = self.g.t_f32();
        let v3 = self.g.m.global(Op::TypeVector, None, &[tf1, 3]);
        let all = self.g.load(v3, var);
        let tf = self.g.t_f32();
        let component = 1 + u32::from(pair);
        let x = self.g.op(Op::CompositeExtract, tf, &[all, component]);
        Ok(self.g.as_bits(x))
    }

    /// `v_interp_p1` + `v_interp_p2` of one attribute channel become the channel of an `Input`
    /// variable (p1 holds the value, p2 passes it on); `v_interp_mov p0` reads a flat one.
    fn interp(&mut self, c: &Ctx<Gen>) -> R<Opd<Gen>> {
        let i = &c.inst.instr;
        let name = i.name();
        let StageIo::Pixel(ps) = self.io() else {
            return unsupported(name);
        };
        let dst = c.inst.dsts.first().map(|d| d.0);
        if name == "v_interp_p2_f32" {
            let old = c.imps.iter().find(|(r, _)| Some(*r) == dst);
            return match old {
                Some(&(_, o)) => Ok(o),
                None => bad("v_interp_p2 without the old value of its destination"),
            };
        }
        let Some((attr, chan)) = attr_of(i) else {
            return bad("an interpolation without its attribute");
        };
        let Some(a) = ps.attrs.get(&attr) else {
            return unsupported("interpolation of an attribute the stage data does not list");
        };
        if a.usage != 6 {
            return unsupported("a pixel input that is not a generic attribute");
        }
        let mode = if name == "v_interp_mov_f32" {
            if i.intrp.vsrc != 2 {
                return unsupported("v_interp_mov of p10 / p20");
            }
            (true, false, false, false)
        } else {
            let from_entry = bary_of(i).and_then(|n| {
                let arg = c
                    .inst
                    .srcs
                    .iter()
                    .flatten()
                    .any(|s| matches!(s, Src::Val(v) if self.entry_root(*v) == Some(n)));
                arg.then(|| ps.vgprs.get(&n).copied()).flatten()
            });
            match from_entry {
                Some(PsVgpr::Bary {
                    linear,
                    centroid,
                    sample,
                    ..
                }) => (a.flat, linear || a.linear, centroid, sample),
                // the program computed (or overwrote) its barycentric value: fall back to the
                // mode the stage data declares for the attribute
                _ => (a.flat, a.linear, false, false),
            }
        };
        let bits = self.attr_value(attr, a, mode, chan)?;
        // the f16 forms (and a half-precision attribute) hand the arithmetic f16 bits
        Ok(Opd::V(if name.contains("f16") || a.fp16 {
            self.g.pack_half(bits)
        } else {
            bits
        }))
    }

    // -----------------------------------------------------------------------------------
    // Exports

    /// The pointer to component `ch` of an output variable and its scalar type.
    fn out_chan(&mut self, var: u32, scalar: u32, ch: u32) -> u32 {
        let p = self.g.t_ptr(StorageClass::Output, scalar);
        let k = self.g.k(ch);
        self.g.op(Op::AccessChain, p, &[var, k])
    }

    fn out_var(&mut self, loc: u32, class: Class) -> u32 {
        if let Some(&v) = self.st().outputs.get(&(loc, class)) {
            return v;
        }
        let ty = self.vec4(class);
        let v = self.global(StorageClass::Output, ty);
        self.g.m.decorate(v, Decoration::Location, &[loc]);
        self.st().outputs.insert((loc, class), v);
        v
    }

    fn export(&mut self, c: &Ctx<Gen>) -> R<()> {
        let e = c.inst.instr.exp;
        if e.compr {
            return unsupported("compressed export");
        }
        // the enabled channels, in order, are the instruction's sources
        let mut chans: Vec<(u32, u32)> = Vec::new();
        let mut srcs = c.srcs.iter();
        for ch in 0..4u32 {
            if e.en >> ch & 1 != 0 {
                let Some(&o) = srcs.next().and_then(|s| s.first()) else {
                    return bad("an export source is missing");
                };
                chans.push((ch, self.bits_of(o)));
            }
        }
        let io = self.io();
        match (e.target, io) {
            (9, _) => Ok(()),
            (12, StageIo::Vertex(_)) => {
                let v4 = self.vec4(Class::Float);
                let var = match self.st().position {
                    Some(v) => v,
                    None => {
                        let v = self.global(StorageClass::Output, v4);
                        self.g
                            .m
                            .decorate(v, Decoration::BuiltIn, &[BuiltIn::Position as u32]);
                        self.st().position = Some(v);
                        v
                    }
                };
                self.guarded(c.active, |t| {
                    let tf = t.g.t_f32();
                    for &(ch, bits) in &chans {
                        let p = t.out_chan(var, tf, ch);
                        let x = t.g.as_f32(bits);
                        t.g.store(p, x);
                    }
                    Ok(())
                })
            }
            (13 | 14, StageIo::Vertex(_)) => {
                let base = 4 * (e.target as u32 - 13);
                let tf = self.g.t_f32();
                let n = self.g.k(8);
                let arr = self.g.m.global(Op::TypeArray, None, &[tf, n]);
                let var = match self.st().clip {
                    Some(v) => v,
                    None => {
                        self.g.m.capability(Capability::ClipDistance);
                        let v = self.global(StorageClass::Output, arr);
                        self.g
                            .m
                            .decorate(v, Decoration::BuiltIn, &[BuiltIn::ClipDistance as u32]);
                        self.st().clip = Some(v);
                        v
                    }
                };
                self.guarded(c.active, |t| {
                    for &(ch, bits) in &chans {
                        let p = t.out_chan(var, tf, base + ch);
                        let x = t.g.as_f32(bits);
                        t.g.store(p, x);
                    }
                    Ok(())
                })
            }
            (15, StageIo::Vertex(_)) => unsupported("exp pos3"),
            (13 | 14, StageIo::Mesh(m)) if m.clip => {
                let base = 4 * (e.target as u32 - 13);
                let tf = self.g.t_f32();
                let n8 = self.g.k(8);
                let nv = self.g.k(u32::from(m.max_vertices));
                let inner = self.g.m.global(Op::TypeArray, None, &[tf, n8]);
                let arr = self.g.m.global(Op::TypeArray, None, &[inner, nv]);
                let var = match self.st().clip {
                    Some(v) => v,
                    None => {
                        self.g.m.capability(Capability::ClipDistance);
                        let v = self.global(StorageClass::Output, arr);
                        self.g
                            .m
                            .decorate(v, Decoration::BuiltIn, &[BuiltIn::ClipDistance as u32]);
                        self.st().clip = Some(v);
                        v
                    }
                };
                let tu = self.g.t_u32();
                let tid = self.load_builtin(BuiltIn::LocalInvocationIndex, tu);
                let inside = self.mesh_output_slot(tid, m.max_vertices);
                let active = match c.active {
                    Some(a) => {
                        let tb = self.g.t_bool();
                        Some(self.g.op(Op::LogicalAnd, tb, &[a, inside]))
                    }
                    None => Some(inside),
                };
                self.guarded(active, |t| {
                    for &(ch, bits) in &chans {
                        let tf = t.g.t_f32();
                        let tp = t.g.t_ptr(StorageClass::Output, tf);
                        let k = t.g.k(base + ch);
                        let p = t.g.op(Op::AccessChain, tp, &[var, tid, k]);
                        let x = t.g.as_f32(bits);
                        t.g.store(p, x);
                    }
                    Ok(())
                })
            }
            (13..=15, StageIo::Mesh(_)) => unsupported("exp pos1..3 without clip distances"),
            (32..=63, StageIo::Vertex(vs)) => {
                let Some(&loc) = vs.params.get(&(e.target - 32)) else {
                    return Ok(()); // nothing reads this parameter
                };
                let var = self.out_var(loc, Class::Float);
                self.guarded(c.active, |t| {
                    let tf = t.g.t_f32();
                    for &(ch, bits) in &chans {
                        let p = t.out_chan(var, tf, ch);
                        let x = t.g.as_f32(bits);
                        t.g.store(p, x);
                    }
                    Ok(())
                })
            }
            (0..=7, StageIo::Pixel(ps)) => {
                let class = ps
                    .targets
                    .get(e.target as usize)
                    .copied()
                    .unwrap_or(Class::Float);
                let a8 = ps.a8.get(e.target as usize).copied().unwrap_or(false);
                let var = self.out_var(u32::from(e.target), class);
                self.guarded(c.active, |t| {
                    let ty = t.scalar(class);
                    for &(ch, bits) in &chans {
                        // A8 is stored as R8: the exported alpha is the stored value, in red
                        // (and stays in alpha for the blend factors that read it).
                        let ch = if a8 && ch == 3 {
                            let p = t.out_chan(var, ty, 0);
                            let x = t.typed_from_bits(class, bits);
                            t.g.store(p, x);
                            3
                        } else if a8 {
                            continue;
                        } else {
                            ch
                        };
                        let p = t.out_chan(var, ty, ch);
                        let x = t.typed_from_bits(class, bits);
                        t.g.store(p, x);
                    }
                    Ok(())
                })
            }
            (8, StageIo::Pixel(_)) => self.export_z(c, &chans),
            // the mesh stage: `exp pos0` is this thread's vertex position and `exp prim` its
            // primitive's three indices (10 bits each, bit 31 culls it)
            (12, StageIo::Mesh(m)) => {
                let var = match self.st().mesh_pos {
                    Some(v) => v,
                    None => {
                        let v4 = self.vec4(Class::Float);
                        let n = self.g.k(u32::from(m.max_vertices));
                        let arr = self.g.m.global(Op::TypeArray, None, &[v4, n]);
                        let v = self.global(StorageClass::Output, arr);
                        self.g
                            .m
                            .decorate(v, Decoration::BuiltIn, &[BuiltIn::Position as u32]);
                        self.st().mesh_pos = Some(v);
                        v
                    }
                };
                let tu = self.g.t_u32();
                let tid = self.load_builtin(BuiltIn::LocalInvocationIndex, tu);
                self.guarded(c.active, |t| {
                    let tf = t.g.t_f32();
                    let v4 = t.vec4(Class::Float);
                    let p = t.g.t_ptr(StorageClass::Output, v4);
                    let ptr = t.g.op(Op::AccessChain, p, &[var, tid]);
                    // the exported channels; the rest of the position reads as the console
                    // leaves it (w = 1: a position the rasteriser keeps)
                    let zero_f = t.g.fconst(0.0);
                    let mut comps = [zero_f; 4];
                    if let Some(w) = comps.get_mut(3) {
                        *w = t.g.fconst(1.0);
                    }
                    for &(ch, bits) in &chans {
                        if let Some(c) = comps.get_mut(ch as usize) {
                            *c = t.g.as_f32(bits);
                        }
                    }
                    let _ = tf;
                    let v = t.g.op(Op::CompositeConstruct, v4, &comps);
                    t.g.store(ptr, v);
                    Ok(())
                })
            }
            (20, StageIo::Mesh(m)) => {
                let var = match self.st().mesh_prim {
                    Some(v) => v,
                    None => {
                        let tu = self.g.t_u32();
                        let v3 = self.g.m.global(Op::TypeVector, None, &[tu, 3]);
                        let n = self.g.k(u32::from(m.max_primitives));
                        let arr = self.g.m.global(Op::TypeArray, None, &[v3, n]);
                        let v = self.global(StorageClass::Output, arr);
                        self.g.m.decorate(
                            v,
                            Decoration::BuiltIn,
                            &[BuiltIn::PrimitiveTriangleIndicesEXT as u32],
                        );
                        self.st().mesh_prim = Some(v);
                        v
                    }
                };
                let tu = self.g.t_u32();
                let tid = self.load_builtin(BuiltIn::LocalInvocationIndex, tu);
                let Some(&(_, bits)) = chans.first() else {
                    return bad("a primitive export without indices");
                };
                self.guarded(c.active, |t| {
                    let tu = t.g.t_u32();
                    let tb = t.g.t_bool();
                    let v3 = t.g.m.global(Op::TypeVector, None, &[tu, 3]);
                    let p = t.g.t_ptr(StorageClass::Output, v3);
                    let ptr = t.g.op(Op::AccessChain, p, &[var, tid]);
                    // bit 31 means "no primitive": zero indices are a primitive with no area
                    let k31 = t.g.k(31);
                    let z = t.g.k(0);
                    let b31 = t.g.op(Op::ShiftRightLogical, tu, &[bits, k31]);
                    let culled = t.g.op(Op::INotEqual, tb, &[b31, z]);
                    let mut idx = [z; 3];
                    // a primitive index is a vertex slot (10 bits on the console); a wrong
                    // value past the mesh's vertices would make the rasterizer read out of the
                    // position array, so clamp it to the last valid slot
                    let maxv = t.g.k(u32::from(m.max_vertices.saturating_sub(1)));
                    for (k, slot) in idx.iter_mut().enumerate() {
                        let sh = t.g.k(10 * k as u32);
                        let i = t.g.op(Op::ShiftRightLogical, tu, &[bits, sh]);
                        let mask = t.g.k(0x3ff);
                        let i = t.g.op(Op::BitwiseAnd, tu, &[i, mask]);
                        let i = t.g.ibin(super::super::alu::IBin::UMin, i, maxv);
                        *slot = t.g.select(culled, z, i);
                    }
                    let v = t.g.op(Op::CompositeConstruct, v3, &idx);
                    t.g.store(ptr, v);
                    Ok(())
                })
            }
            (32..=63, StageIo::Mesh(m)) => {
                let Some(&loc) = m.params.get(&(e.target - 32)) else {
                    return Ok(()); // nothing reads this parameter
                };
                let var = match self.st().outputs.get(&(loc, Class::Float)) {
                    Some(&v) => v,
                    None => {
                        let v4 = self.vec4(Class::Float);
                        let n = self.g.k(u32::from(m.max_vertices));
                        let arr = self.g.m.global(Op::TypeArray, None, &[v4, n]);
                        let v = self.global(StorageClass::Output, arr);
                        self.g.m.decorate(v, Decoration::Location, &[loc]);
                        self.st().outputs.insert((loc, Class::Float), v);
                        v
                    }
                };
                let tu = self.g.t_u32();
                let tid = self.load_builtin(BuiltIn::LocalInvocationIndex, tu);
                let inside = self.mesh_output_slot(tid, m.max_vertices);
                let active = match c.active {
                    Some(a) => {
                        let tb = self.g.t_bool();
                        Some(self.g.op(Op::LogicalAnd, tb, &[a, inside]))
                    }
                    None => Some(inside),
                };
                self.guarded(active, |t| {
                    let tf = t.g.t_f32();
                    let v4 = t.vec4(Class::Float);
                    let p = t.g.t_ptr(StorageClass::Output, v4);
                    let ptr = t.g.op(Op::AccessChain, p, &[var, tid]);
                    let zero_f = t.g.fconst(0.0);
                    let mut comps = [zero_f; 4];
                    for &(ch, bits) in &chans {
                        if let Some(c) = comps.get_mut(ch as usize) {
                            *c = t.g.as_f32(bits);
                        }
                    }
                    let _ = tf;
                    let v = t.g.op(Op::CompositeConstruct, v4, &comps);
                    t.g.store(ptr, v);
                    Ok(())
                })
            }
            _ => unsupported(&format!("exp target {}", e.target)),
        }
    }

    /// `exp mrtz`: channel 0 depth, 1 stencil reference, 2 sample mask.
    fn export_z(&mut self, c: &Ctx<Gen>, chans: &[(u32, u32)]) -> R<()> {
        for &(ch, bits) in chans {
            match ch {
                0 => {
                    let tf = self.g.t_f32();
                    let var = match self.st().depth {
                        Some(v) => v,
                        None => {
                            let v = self.global(StorageClass::Output, tf);
                            self.g
                                .m
                                .decorate(v, Decoration::BuiltIn, &[BuiltIn::FragDepth as u32]);
                            self.st().depth = Some(v);
                            v
                        }
                    };
                    self.guarded(c.active, |t| {
                        let x = t.g.as_f32(bits);
                        t.g.store(var, x);
                        Ok(())
                    })?;
                }
                1 => {
                    let ti = self.t_i32();
                    let var = match self.st().stencil {
                        Some(v) => v,
                        None => {
                            self.g.m.capability(Capability::StencilExportEXT);
                            self.g.m.extension("SPV_EXT_shader_stencil_export");
                            let v = self.global(StorageClass::Output, ti);
                            self.g.m.decorate(
                                v,
                                Decoration::BuiltIn,
                                &[BuiltIn::FragStencilRefEXT as u32],
                            );
                            self.st().stencil = Some(v);
                            v
                        }
                    };
                    self.guarded(c.active, |t| {
                        let x = t.typed_from_bits(Class::Sint, bits);
                        t.g.store(var, x);
                        Ok(())
                    })?;
                }
                2 => {
                    let tu = self.g.t_u32();
                    let one = self.g.k(1);
                    let arr = self.g.m.global(Op::TypeArray, None, &[tu, one]);
                    let var = match self.st().mask_out {
                        Some(v) => v,
                        None => {
                            let v = self.global(StorageClass::Output, arr);
                            self.g.m.decorate(
                                v,
                                Decoration::BuiltIn,
                                &[BuiltIn::SampleMask as u32],
                            );
                            self.st().mask_out = Some(v);
                            v
                        }
                    };
                    self.guarded(c.active, |t| {
                        let p = t.out_chan(var, tu, 0);
                        t.g.store(p, bits);
                        Ok(())
                    })?;
                }
                _ => return unsupported("exp mrtz alpha channel"),
            }
        }
        Ok(())
    }
}
