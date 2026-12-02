//! SM4/SM5 vertex and pixel programs to SPIR-V (Vulkan 1.2), through the module builder of
//! `shader::spirv`.
//!
//! The D3D11 binding model is mapped onto fixed descriptor sets: constant buffers `b#` are
//! uniform buffers in set 0, textures `t#` sampled images in set 1, samplers `s#` in set 2 (all
//! with binding = register). Registers are `vec4` of float bits in Private variables; integer
//! instructions bitcast around their operation. Inputs and outputs follow the signature (vertex
//! inputs and interstage values are locations = register numbers; system values are built-ins).
//! Outputs are written through shadow registers copied out before every return.
//!
//! Not translated (refused with the first reason): geometry/hull/domain/compute programs, shader
//! model 5.1, switch, subroutines, UAVs and raw/structured buffers, multisampled textures,
//! clip/cull distances, indexed inputs and outputs, doubles, and the opcodes not listed in `alu`.

use super::container::{Container, SigElement};
use super::decode::{ty, Index, Inst, Modifier, Operand, Program, ProgramKind, Select};
use crate::fx::{HashMap, HashSet};
use crate::shader::spirv::builder::{inst, Module};
use spirv::{BuiltIn, Capability, Decoration, ExecutionMode, ExecutionModel, Op, StorageClass};

#[derive(Debug)]
pub struct Unsupported(pub String);

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

type R<T> = Result<T, Unsupported>;

fn un<T>(s: impl Into<String>) -> R<T> {
    Err(Unsupported(s.into()))
}

/// Descriptor sets of the D3D11 binding model.
pub const SET_CBUFFER: u32 = 0;
pub const SET_TEXTURE: u32 = 1;
pub const SET_SAMPLER: u32 = 2;
/// A vertex and a pixel program share the three sets, so the pixel stage's registers sit above
/// the vertex stage's slots (14 constant buffers, 128 resources, 16 samplers).
pub const PS_CBUFFER_BASE: u32 = 14;
pub const PS_TEXTURE_BASE: u32 = 128;
pub const PS_SAMPLER_BASE: u32 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum K {
    F,
    I,
    U,
}

enum InKind {
    /// A vec4 input of this component type.
    Vec(K),
    /// A scalar built-in of this type (vertex or instance index).
    Scalar(K),
    FragCoord,
    Front,
}

struct Input {
    var: u32,
    kind: InKind,
}

#[derive(Clone, Copy)]
enum OutKind {
    Vec(K),
    Position,
    /// A scalar built-in (layer, viewport index) written from component x.
    Scalar(K),
}

struct Output {
    shadow: u32,
    var: u32,
    kind: OutKind,
}

struct Tex {
    var: u32,
    dim: u32,
    arrayed: bool,
    ret: K,
}

enum Frame {
    If {
        merge: u32,
        els: u32,
        has_else: bool,
    },
    Loop {
        merge: u32,
        cont: u32,
    },
}

const GLSL_ROUND_EVEN: u32 = 2;
const GLSL_TRUNC: u32 = 3;
const GLSL_FABS: u32 = 4;
const GLSL_FLOOR: u32 = 8;
const GLSL_CEIL: u32 = 9;
const GLSL_FRACT: u32 = 10;
const GLSL_SIN: u32 = 13;
const GLSL_COS: u32 = 14;
const GLSL_EXP2: u32 = 29;
const GLSL_LOG2: u32 = 30;
const GLSL_SQRT: u32 = 31;
const GLSL_RSQRT: u32 = 32;
const GLSL_FMIN: u32 = 37;
const GLSL_UMIN: u32 = 38;
const GLSL_SMIN: u32 = 39;
const GLSL_FMAX: u32 = 40;
const GLSL_UMAX: u32 = 41;
const GLSL_SMAX: u32 = 42;
const GLSL_FCLAMP: u32 = 43;
const GLSL_SABS: u32 = 5;

struct Tx<'a> {
    m: Module,
    prog: &'a Program,
    sig_in: Vec<SigElement>,
    sig_out: Vec<SigElement>,
    glsl: u32,
    code: Vec<u32>,
    term: bool,
    iface: Vec<u32>,
    temps: HashMap<u32, u32>,
    indexable: HashMap<u32, (u32, u32)>,
    inputs: HashMap<u32, Input>,
    outputs: HashMap<u32, Output>,
    depth_shadow: Option<u32>,
    cbs: HashMap<u32, u32>,
    texs: HashMap<u32, Tex>,
    samplers: HashMap<u32, u32>,
    shadow_tex: HashSet<u32>,
    icb: Option<(u32, u32)>,
    frames: Vec<Frame>,
    loop_heads: Vec<u32>,
    img_types: HashMap<u32, u32>,
    depth_var: Option<u32>,
    pixel: bool,
}

pub fn translate(c: &Container, p: &Program) -> Result<Vec<u32>, Unsupported> {
    let pixel = match p.kind {
        ProgramKind::Vertex => false,
        ProgramKind::Pixel => true,
        k => return un(format!("stage {}", k.name())),
    };
    if p.major != 4 && !(p.major == 5 && p.minor == 0) {
        return un(format!("shader model {}_{}", p.major, p.minor));
    }
    let mut m = Module::new();
    m.capability(Capability::Shader);
    let glsl = m.ext_import("GLSL.std.450");
    let mut shadow_tex = HashSet::default();
    for i in &p.insts {
        if matches!(i.name(), Some("sample_c" | "sample_c_lz" | "gather4_c")) {
            if let Some(r) = i.operands.get(2).and_then(|o| o.reg()) {
                shadow_tex.insert(r);
            }
        }
    }
    let mut t = Tx {
        m,
        prog: p,
        sig_in: c
            .signature(b"ISGN")
            .or_else(|| c.signature(b"ISG1"))
            .unwrap_or_default(),
        sig_out: c
            .signature(b"OSGN")
            .or_else(|| c.signature(b"OSG1"))
            .or_else(|| c.signature(b"OSG5"))
            .unwrap_or_default(),
        glsl,
        code: Vec::new(),
        term: false,
        iface: Vec::new(),
        temps: HashMap::default(),
        indexable: HashMap::default(),
        inputs: HashMap::default(),
        outputs: HashMap::default(),
        depth_shadow: None,
        cbs: HashMap::default(),
        texs: HashMap::default(),
        samplers: HashMap::default(),
        shadow_tex,
        icb: None,
        frames: Vec::new(),
        loop_heads: Vec::new(),
        img_types: HashMap::default(),
        depth_var: None,
        pixel,
    };
    t.run()
}

impl Tx<'_> {
    // ------------------------------------------------------------------ types and constants

    fn scalar(&mut self, k: K) -> u32 {
        match k {
            K::F => self.m.global(Op::TypeFloat, None, &[32]),
            K::I => self.m.global(Op::TypeInt, None, &[32, 1]),
            K::U => self.m.global(Op::TypeInt, None, &[32, 0]),
        }
    }

    fn vecty(&mut self, k: K, n: u32) -> u32 {
        let s = self.scalar(k);
        if n == 1 {
            s
        } else {
            self.m.global(Op::TypeVector, None, &[s, n])
        }
    }

    fn boolty(&mut self, n: u32) -> u32 {
        let b = self.m.global(Op::TypeBool, None, &[]);
        if n == 1 {
            b
        } else {
            self.m.global(Op::TypeVector, None, &[b, n])
        }
    }

    fn ptr(&mut self, class: StorageClass, pointee: u32) -> u32 {
        self.m
            .global(Op::TypePointer, None, &[class as u32, pointee])
    }

    fn const_bits(&mut self, k: K, bits: u32) -> u32 {
        let t = self.scalar(k);
        self.m.global(Op::Constant, Some(t), &[bits])
    }

    fn cf(&mut self, v: f32) -> u32 {
        self.const_bits(K::F, v.to_bits())
    }

    fn cu(&mut self, v: u32) -> u32 {
        self.const_bits(K::U, v)
    }

    fn splat_const(&mut self, k: K, bits: u32) -> u32 {
        let c = self.const_bits(k, bits);
        let v4 = self.vecty(k, 4);
        self.m.global(Op::ConstantComposite, Some(v4), &[c; 4])
    }

    // ------------------------------------------------------------------ code

    fn push(&mut self, op: Op, ops: &[u32]) {
        if self.term {
            let l = self.m.id();
            self.code.extend(inst(Op::Label, &[l]));
            self.term = false;
        }
        self.code.extend(inst(op, ops));
    }

    fn terminate(&mut self, op: Op, ops: &[u32]) {
        self.push(op, ops);
        self.term = true;
    }

    /// Starts block `id`, branching to it first when the current one is open.
    fn label(&mut self, id: u32) {
        if !self.term {
            self.code.extend(inst(Op::Branch, &[id]));
        }
        self.code.extend(inst(Op::Label, &[id]));
        self.term = false;
    }

    fn def(&mut self, op: Op, ty: u32, ops: &[u32]) -> u32 {
        let id = self.m.id();
        let mut v = vec![ty, id];
        v.extend_from_slice(ops);
        self.push(op, &v);
        id
    }

    fn ext(&mut self, ty: u32, inst_no: u32, args: &[u32]) -> u32 {
        let mut v = vec![self.glsl, inst_no];
        v.extend_from_slice(args);
        self.def(Op::ExtInst, ty, &v)
    }

    fn bitcast(&mut self, id: u32, from: K, to: K, n: u32) -> u32 {
        if from == to {
            return id;
        }
        let t = self.vecty(to, n);
        self.def(Op::Bitcast, t, &[id])
    }

    fn shuffle(&mut self, a: u32, b: u32, k: K, comps: &[u32]) -> u32 {
        let t = self.vecty(k, comps.len() as u32);
        let mut v = vec![a, b];
        v.extend_from_slice(comps);
        self.def(Op::VectorShuffle, t, &v)
    }

    fn extract(&mut self, v: u32, k: K, i: u32) -> u32 {
        let t = self.scalar(k);
        self.def(Op::CompositeExtract, t, &[v, i])
    }

    fn construct(&mut self, k: K, parts: &[u32]) -> u32 {
        let t = self.vecty(k, parts.len() as u32);
        self.def(Op::CompositeConstruct, t, parts)
    }

    fn splat(&mut self, s: u32, k: K) -> u32 {
        self.construct(k, &[s; 4])
    }

    // ------------------------------------------------------------------ declarations

    fn sig(list: &[SigElement], reg: u32) -> Option<&SigElement> {
        list.iter().find(|e| e.register == reg)
    }

    fn comp_kind(e: Option<&SigElement>) -> K {
        match e.map(|e| e.component_type) {
            Some(1) => K::U,
            Some(2) => K::I,
            _ => K::F,
        }
    }

    fn declare_input(&mut self, i: &Inst) -> R<()> {
        let name = i.name().unwrap_or("");
        let o = &i.operands[0];
        if o.ty != ty::INPUT {
            // vPrim, vCoverage, thread ids... are not translated
            return un(format!("input operand type {}", o.type_name()));
        }
        let Some(reg) = o.reg() else {
            return un("indexed input declaration");
        };
        if o.indices.len() != 1 {
            return un("input with control-point index");
        }
        let sv = match name {
            "dcl_input_sgv" | "dcl_input_siv" | "dcl_input_ps_sgv" | "dcl_input_ps_siv" => {
                i.imm.first().copied().unwrap_or(0)
            }
            _ => 0,
        };
        let v4f = self.vecty(K::F, 4);
        let (var, kind) = match sv {
            0 => {
                let e = Self::sig(&self.sig_in, reg).cloned();
                let k = Self::comp_kind(e.as_ref());
                let vt = self.vecty(k, 4);
                let pt = self.ptr(StorageClass::Input, vt);
                let var = self.m.global_var(pt, StorageClass::Input, None);
                self.m.decorate(var, Decoration::Location, &[reg]);
                if self.pixel {
                    // dcl_input_ps carries the interpolation mode in the control bits
                    match i.control & 0xf {
                        1 => self.m.decorate(var, Decoration::Flat, &[]),
                        3 | 5 => {
                            self.m.decorate(var, Decoration::Centroid, &[]);
                            if i.control & 0xf == 5 {
                                self.m.decorate(var, Decoration::NoPerspective, &[]);
                            }
                        }
                        4 | 7 => self.m.decorate(var, Decoration::NoPerspective, &[]),
                        _ => {}
                    }
                    if k != K::F {
                        self.m.decorate(var, Decoration::Flat, &[]);
                    }
                }
                (var, InKind::Vec(k))
            }
            1 if self.pixel => {
                let pt = self.ptr(StorageClass::Input, v4f);
                let var = self.m.global_var(pt, StorageClass::Input, None);
                self.m
                    .decorate(var, Decoration::BuiltIn, &[BuiltIn::FragCoord as u32]);
                (var, InKind::FragCoord)
            }
            9 if self.pixel => {
                let b = self.boolty(1);
                let pt = self.ptr(StorageClass::Input, b);
                let var = self.m.global_var(pt, StorageClass::Input, None);
                self.m
                    .decorate(var, Decoration::BuiltIn, &[BuiltIn::FrontFacing as u32]);
                (var, InKind::Front)
            }
            6 | 8 if !self.pixel => {
                let t = self.scalar(K::I);
                let pt = self.ptr(StorageClass::Input, t);
                let var = self.m.global_var(pt, StorageClass::Input, None);
                let b = if sv == 6 {
                    BuiltIn::VertexIndex
                } else {
                    BuiltIn::InstanceIndex
                };
                self.m.decorate(var, Decoration::BuiltIn, &[b as u32]);
                (var, InKind::Scalar(K::I))
            }
            n => return un(format!("input system value {n}")),
        };
        self.iface.push(var);
        self.inputs.insert(reg, Input { var, kind });
        Ok(())
    }

    fn private_v4(&mut self) -> u32 {
        let v4f = self.vecty(K::F, 4);
        let pt = self.ptr(StorageClass::Private, v4f);
        let zero = self.splat_const(K::F, 0);
        let v = self.m.global_var(pt, StorageClass::Private, Some(zero));
        self.iface.push(v);
        v
    }

    fn declare_output(&mut self, i: &Inst) -> R<()> {
        let name = i.name().unwrap_or("");
        let o = &i.operands[0];
        if o.ty == ty::OUTPUT_DEPTH {
            if !self.pixel {
                return un("depth output in a vertex shader");
            }
            let v = self.private_v4();
            self.depth_shadow = Some(v);
            let f = self.scalar(K::F);
            let pt = self.ptr(StorageClass::Output, f);
            let var = self.m.global_var(pt, StorageClass::Output, None);
            self.m
                .decorate(var, Decoration::BuiltIn, &[BuiltIn::FragDepth as u32]);
            self.iface.push(var);
            self.depth_var = Some(var);
            return Ok(());
        }
        if o.ty != ty::OUTPUT {
            return un(format!("output operand type {}", o.type_name()));
        }
        let Some(reg) = o.reg() else {
            return un("indexed output declaration");
        };
        let sv = if name == "dcl_output_siv" || name == "dcl_output_sgv" {
            i.imm.first().copied().unwrap_or(0)
        } else {
            0
        };
        let v4f = self.vecty(K::F, 4);
        let (var, kind) = match sv {
            0 => {
                let e = Self::sig(&self.sig_out, reg).cloned();
                let k = Self::comp_kind(e.as_ref());
                let vt = self.vecty(k, 4);
                let pt = self.ptr(StorageClass::Output, vt);
                let var = self.m.global_var(pt, StorageClass::Output, None);
                self.m.decorate(var, Decoration::Location, &[reg]);
                (var, OutKind::Vec(k))
            }
            1 if !self.pixel => {
                let pt = self.ptr(StorageClass::Output, v4f);
                let var = self.m.global_var(pt, StorageClass::Output, None);
                self.m
                    .decorate(var, Decoration::BuiltIn, &[BuiltIn::Position as u32]);
                (var, OutKind::Position)
            }
            4 | 5 if !self.pixel => {
                let (b, cap) = if sv == 4 {
                    (BuiltIn::Layer, Capability::ShaderLayer)
                } else {
                    (BuiltIn::ViewportIndex, Capability::ShaderViewportIndex)
                };
                self.m.capability(cap);
                let t = self.scalar(K::I);
                let pt = self.ptr(StorageClass::Output, t);
                let var = self.m.global_var(pt, StorageClass::Output, None);
                self.m.decorate(var, Decoration::BuiltIn, &[b as u32]);
                (var, OutKind::Scalar(K::I))
            }
            n => return un(format!("output system value {n}")),
        };
        self.iface.push(var);
        let shadow = self.private_v4();
        self.outputs.insert(reg, Output { shadow, var, kind });
        Ok(())
    }

    fn declare_cbuffer(&mut self, i: &Inst) -> R<()> {
        let o = &i.operands[0];
        if o.indices.len() != 2 {
            return un("constant buffer with a range (sm5.1)");
        }
        let (Some(Index::Imm(slot)), Some(Index::Imm(size))) =
            (o.indices.first(), o.indices.get(1))
        else {
            return un("constant buffer declaration");
        };
        let (slot, size) = (*slot as u32, (*size as u32).clamp(1, 4096));
        let v4f = self.vecty(K::F, 4);
        let n = self.cu(size);
        // the array is fresh, so the struct (keyed by it) is this buffer's own
        let arr = self.m.fresh_array(v4f, n);
        self.m.decorate(arr, Decoration::ArrayStride, &[16]);
        let st = self.m.global(Op::TypeStruct, None, &[arr]);
        self.m.decorate(st, Decoration::Block, &[]);
        self.m.member_decorate(st, 0, Decoration::Offset, &[0]);
        let pt = self.ptr(StorageClass::Uniform, st);
        let var = self.m.global_var(pt, StorageClass::Uniform, None);
        self.m
            .decorate(var, Decoration::DescriptorSet, &[SET_CBUFFER]);
        let base = if self.pixel { PS_CBUFFER_BASE } else { 0 };
        self.m.decorate(var, Decoration::Binding, &[slot + base]);
        self.iface.push(var);
        self.cbs.insert(slot, var);
        Ok(())
    }

    fn declare_resource(&mut self, i: &Inst) -> R<()> {
        let o = &i.operands[0];
        let Some(reg) = o.reg() else {
            return un("resource declaration");
        };
        if o.indices.len() != 1 {
            return un("resource range (sm5.1)");
        }
        let dim = i.control & 0x1f;
        let ret = match i.imm.first().map(|r| r & 0xf) {
            Some(3) => K::I,
            Some(4) => K::U,
            _ => K::F,
        };
        // spirv Dim, array flag and extra capability
        let (d, arrayed) = match dim {
            1 => {
                self.m.capability(Capability::SampledBuffer);
                (spirv::Dim::DimBuffer, false)
            }
            2 | 7 => {
                self.m.capability(Capability::Sampled1D);
                (spirv::Dim::Dim1D, dim == 7)
            }
            3 | 8 => (spirv::Dim::Dim2D, dim == 8),
            5 => (spirv::Dim::Dim3D, false),
            6 | 10 => {
                if dim == 10 {
                    self.m.capability(Capability::ImageCubeArray);
                }
                (spirv::Dim::DimCube, dim == 10)
            }
            n => return un(format!("resource dimension {n}")),
        };
        let st = self.scalar(ret);
        let depth = self.shadow_tex.contains(&reg) as u32;
        let img = self.m.global(
            Op::TypeImage,
            None,
            &[st, d as u32, depth, arrayed as u32, 0, 1, 0],
        );
        let pt = self.ptr(StorageClass::UniformConstant, img);
        let var = self.m.global_var(pt, StorageClass::UniformConstant, None);
        self.m
            .decorate(var, Decoration::DescriptorSet, &[SET_TEXTURE]);
        let base = if self.pixel { PS_TEXTURE_BASE } else { 0 };
        self.m.decorate(var, Decoration::Binding, &[reg + base]);
        self.iface.push(var);
        self.img_types.insert(var, img);
        self.texs.insert(
            reg,
            Tex {
                var,
                dim,
                arrayed,
                ret,
            },
        );
        Ok(())
    }

    fn declare_sampler(&mut self, i: &Inst) -> R<()> {
        let Some(reg) = i.operands[0].reg() else {
            return un("sampler declaration");
        };
        let st = self.m.global(Op::TypeSampler, None, &[]);
        let pt = self.ptr(StorageClass::UniformConstant, st);
        let var = self.m.global_var(pt, StorageClass::UniformConstant, None);
        self.m
            .decorate(var, Decoration::DescriptorSet, &[SET_SAMPLER]);
        let base = if self.pixel { PS_SAMPLER_BASE } else { 0 };
        self.m.decorate(var, Decoration::Binding, &[reg + base]);
        self.iface.push(var);
        self.samplers.insert(reg, var);
        Ok(())
    }

    fn declare_temps(&mut self, n: u32) {
        for r in 0..n {
            let v = self.private_v4();
            self.temps.insert(r, v);
        }
    }

    fn temp(&mut self, r: u32) -> u32 {
        if let Some(&v) = self.temps.get(&r) {
            return v;
        }
        let v = self.private_v4();
        self.temps.insert(r, v);
        v
    }

    fn declare_indexable(&mut self, i: &Inst) -> R<()> {
        let (Some(&reg), Some(&size)) = (i.imm.first(), i.imm.get(1)) else {
            return un("dcl_indexableTemp");
        };
        let v4f = self.vecty(K::F, 4);
        let n = self.cu(size.max(1));
        let arr = self.m.fresh_array(v4f, n);
        let pt = self.ptr(StorageClass::Private, arr);
        let var = self.m.global_var(pt, StorageClass::Private, None);
        self.iface.push(var);
        self.indexable.insert(reg, (var, size));
        Ok(())
    }

    fn declare_icb(&mut self, i: &Inst) -> R<()> {
        // customdata class 3: dcl_immediate_constant_buffer
        let v4f = self.vecty(K::F, 4);
        let n = (i.imm.len() / 4) as u32;
        if n == 0 {
            return Ok(());
        }
        let mut elems = Vec::new();
        for c in i.imm.as_chunks::<4>().0 {
            let comps: Vec<u32> = c.iter().map(|&b| self.const_bits(K::F, b)).collect();
            elems.push(self.m.global(Op::ConstantComposite, Some(v4f), &comps));
        }
        let cn = self.cu(n);
        let arr = self.m.fresh_array(v4f, cn);
        let init = self.m.global(Op::ConstantComposite, Some(arr), &elems);
        let pt = self.ptr(StorageClass::Private, arr);
        let var = self.m.global_var(pt, StorageClass::Private, Some(init));
        self.iface.push(var);
        self.icb = Some((var, n));
        Ok(())
    }

    // ------------------------------------------------------------------ operands

    fn index_value(&mut self, ix: &Index) -> R<u32> {
        Ok(match ix {
            Index::Imm(v) => self.cu(*v as u32),
            Index::Rel(r) => {
                let v = self.src(r, K::U)?;
                self.extract(v, K::U, 0)
            }
            Index::ImmRel(v, r) => {
                let x = self.src(r, K::U)?;
                let x = self.extract(x, K::U, 0);
                let c = self.cu(*v as u32);
                let u = self.scalar(K::U);
                self.def(Op::IAdd, u, &[x, c])
            }
        })
    }

    /// A pointer to the `vec4` a register operand names (`None` for the null register).
    fn reg_ptr(&mut self, o: &Operand) -> R<Option<u32>> {
        let v4f = self.vecty(K::F, 4);
        Ok(Some(match o.ty {
            ty::TEMP => match o.indices.first() {
                Some(Index::Imm(r)) => self.temp(*r as u32),
                _ => return un("indexed temp"),
            },
            ty::OUTPUT => match o.indices.first() {
                Some(Index::Imm(r)) => match self.outputs.get(&(*r as u32)) {
                    Some(out) => out.shadow,
                    None => return un("undeclared output"),
                },
                _ => return un("indexed output"),
            },
            ty::OUTPUT_DEPTH => match self.depth_shadow {
                Some(v) => v,
                None => return un("undeclared depth output"),
            },
            ty::NULL => return Ok(None),
            ty::INDEXABLE_TEMP => {
                let (Some(Index::Imm(r)), Some(e)) = (o.indices.first(), o.indices.get(1)) else {
                    return un("indexable temp operand");
                };
                let Some(&(var, _)) = self.indexable.get(&(*r as u32)) else {
                    return un("undeclared indexable temp");
                };
                let e = self.index_value(e)?;
                let pt = self.ptr(StorageClass::Private, v4f);
                self.def(Op::AccessChain, pt, &[var, e])
            }
            n => return un(format!("destination operand type {n}")),
        }))
    }

    fn load_reg(&mut self, o: &Operand) -> R<u32> {
        let v4f = self.vecty(K::F, 4);
        match o.ty {
            ty::TEMP | ty::OUTPUT | ty::INDEXABLE_TEMP => {
                let p = self
                    .reg_ptr(o)?
                    .ok_or_else(|| Unsupported("null source".into()))?;
                Ok(self.def(Op::Load, v4f, &[p]))
            }
            ty::INPUT => {
                let Some(Index::Imm(r)) = o.indices.first() else {
                    return un("indexed input");
                };
                if o.indices.len() != 1 {
                    return un("input with control-point index");
                }
                let r = *r as u32;
                let Some(inp) = self.inputs.get(&r) else {
                    return un("undeclared input");
                };
                let (var, kind) = (
                    inp.var,
                    match &inp.kind {
                        InKind::Vec(k) => (0, *k),
                        InKind::Scalar(k) => (1, *k),
                        InKind::FragCoord => (2, K::F),
                        InKind::Front => (3, K::U),
                    },
                );
                match kind {
                    (0, k) => {
                        let vt = self.vecty(k, 4);
                        let v = self.def(Op::Load, vt, &[var]);
                        Ok(self.bitcast(v, k, K::F, 4))
                    }
                    (1, k) => {
                        let st = self.scalar(k);
                        let s = self.def(Op::Load, st, &[var]);
                        let s = self.bitcast(s, k, K::U, 1);
                        let z = self.cu(0);
                        let v = self.construct(K::U, &[s, z, z, z]);
                        Ok(self.bitcast(v, K::U, K::F, 4))
                    }
                    (2, _) => Ok(self.def(Op::Load, v4f, &[var])),
                    _ => {
                        let b = self.boolty(1);
                        let f = self.def(Op::Load, b, &[var]);
                        let (ones, z) = (self.cu(!0), self.cu(0));
                        let u = self.scalar(K::U);
                        let s = self.def(Op::Select, u, &[f, ones, z]);
                        let v = self.construct(K::U, &[s, z, z, z]);
                        Ok(self.bitcast(v, K::U, K::F, 4))
                    }
                }
            }
            ty::CONSTANT_BUFFER => {
                let (Some(Index::Imm(slot)), Some(e)) = (o.indices.first(), o.indices.get(1))
                else {
                    return un("constant buffer operand");
                };
                let Some(&var) = self.cbs.get(&(*slot as u32)) else {
                    return un("undeclared constant buffer");
                };
                let e = self.index_value(e)?;
                let zero = self.cu(0);
                let pt = self.ptr(StorageClass::Uniform, v4f);
                let p = self.def(Op::AccessChain, pt, &[var, zero, e]);
                Ok(self.def(Op::Load, v4f, &[p]))
            }
            ty::IMMEDIATE_CONSTANT_BUFFER => {
                let (Some((var, _)), Some(e)) = (self.icb, o.indices.first()) else {
                    return un("undeclared immediate constant buffer");
                };
                let e = self.index_value(e)?;
                let pt = self.ptr(StorageClass::Private, v4f);
                let p = self.def(Op::AccessChain, pt, &[var, e]);
                Ok(self.def(Op::Load, v4f, &[p]))
            }
            n => un(format!("source operand type {n}")),
        }
    }

    /// A source operand as a `vec4` of `k`, swizzle and modifier applied.
    fn src(&mut self, o: &Operand, k: K) -> R<u32> {
        let mut v = if o.ty == ty::IMMEDIATE32 {
            let w: Vec<u32> = if o.imm.len() == 1 {
                vec![o.imm[0]; 4]
            } else {
                o.imm.clone()
            };
            let comps: Vec<u32> = w.iter().map(|&b| self.const_bits(k, b)).collect();
            let t = self.vecty(k, 4);
            self.m.global(Op::ConstantComposite, Some(t), &comps)
        } else {
            let raw = self.load_reg(o)?;
            let sw = match o.select {
                Select::Swizzle(w) => Some(w),
                Select::Scalar(c) => Some([c; 4]),
                _ => None,
            };
            let raw = match sw {
                Some(w) if w != [0, 1, 2, 3] => {
                    let c: Vec<u32> = w.iter().map(|&x| x as u32).collect();
                    self.shuffle(raw, raw, K::F, &c)
                }
                _ => raw,
            };
            self.bitcast(raw, K::F, k, 4)
        };
        let t = self.vecty(k, 4);
        if matches!(o.modifier, Modifier::Abs | Modifier::AbsNeg) {
            v = match k {
                K::F => self.ext(t, GLSL_FABS, &[v]),
                _ => self.ext(t, GLSL_SABS, &[v]),
            };
        }
        if matches!(o.modifier, Modifier::Neg | Modifier::AbsNeg) {
            v = match k {
                K::F => self.def(Op::FNegate, t, &[v]),
                _ => self.def(Op::SNegate, t, &[v]),
            };
        }
        Ok(v)
    }

    /// The scalar a source selects (component 0 of its swizzled value).
    fn src_scalar(&mut self, o: &Operand, k: K) -> R<u32> {
        let v = self.src(o, k)?;
        Ok(self.extract(v, k, 0))
    }

    /// Writes `val` (a `vec4` of float bits) through the destination's write mask.
    fn write(&mut self, dst: &Operand, val: u32, sat: bool) -> R<()> {
        let Some(p) = self.reg_ptr(dst)? else {
            return Ok(());
        };
        let v4f = self.vecty(K::F, 4);
        let mut val = val;
        if sat {
            let (z, o) = (
                self.splat_const(K::F, 0),
                self.splat_const(K::F, 1f32.to_bits()),
            );
            val = self.ext(v4f, GLSL_FCLAMP, &[val, z, o]);
        }
        let mask = match dst.select {
            Select::Mask(m) => m,
            _ => 0xf,
        };
        if mask == 0xf {
            self.push(Op::Store, &[p, val]);
        } else if mask != 0 {
            let old = self.def(Op::Load, v4f, &[p]);
            let comps: Vec<u32> = (0..4)
                .map(|c| if mask >> c & 1 != 0 { 4 + c } else { c })
                .collect();
            let merged = self.shuffle(old, val, K::F, &comps);
            self.push(Op::Store, &[p, merged]);
        }
        Ok(())
    }

    /// Results of kind `k` are bitcast to float bits and written.
    fn write_k(&mut self, dst: &Operand, val: u32, k: K, sat: bool) -> R<()> {
        let v = self.bitcast(val, k, K::F, 4);
        self.write(dst, v, sat)
    }

    // ------------------------------------------------------------------ instructions

    fn ops(i: &Inst, n: usize) -> R<&[Operand]> {
        if i.operands.len() < n {
            return un(format!("{}: operand count", i.name().unwrap_or("?")));
        }
        Ok(&i.operands)
    }

    fn cond(&mut self, i: &Inst, o: &Operand) -> R<u32> {
        let x = self.src_scalar(o, K::U)?;
        let z = self.cu(0);
        let b = self.boolty(1);
        let nonzero = i.control & (1 << 7) != 0;
        Ok(self.def(if nonzero { Op::INotEqual } else { Op::IEqual }, b, &[x, z]))
    }

    fn mask_select(&mut self, cmp: u32) -> u32 {
        let (ones, z) = (self.splat_const(K::U, !0), self.splat_const(K::U, 0));
        let t = self.vecty(K::U, 4);
        let u = self.def(Op::Select, t, &[cmp, ones, z]);
        self.bitcast(u, K::U, K::F, 4)
    }

    fn alu(&mut self, i: &Inst) -> R<()> {
        let name = i.name().unwrap_or("");
        let sat = i.saturate();
        let o = &i.operands;
        let tf = self.vecty(K::F, 4);
        let tu = self.vecty(K::U, 4);
        let ti = self.vecty(K::I, 4);
        let tb = self.boolty(4);
        match name {
            "mov" => {
                Self::ops(i, 2)?;
                let a = self.src(&o[1], K::F)?;
                self.write(&o[0], a, sat)
            }
            "add" | "mul" | "div" | "min" | "max" => {
                Self::ops(i, 3)?;
                let (a, b) = (self.src(&o[1], K::F)?, self.src(&o[2], K::F)?);
                let r = match name {
                    "add" => self.def(Op::FAdd, tf, &[a, b]),
                    "mul" => self.def(Op::FMul, tf, &[a, b]),
                    "div" => self.def(Op::FDiv, tf, &[a, b]),
                    "min" => self.ext(tf, GLSL_FMIN, &[a, b]),
                    _ => self.ext(tf, GLSL_FMAX, &[a, b]),
                };
                self.write(&o[0], r, sat)
            }
            "mad" => {
                Self::ops(i, 4)?;
                let (a, b, c) = (
                    self.src(&o[1], K::F)?,
                    self.src(&o[2], K::F)?,
                    self.src(&o[3], K::F)?,
                );
                let m = self.def(Op::FMul, tf, &[a, b]);
                let r = self.def(Op::FAdd, tf, &[m, c]);
                self.write(&o[0], r, sat)
            }
            "dp2" | "dp3" | "dp4" => {
                Self::ops(i, 3)?;
                let n = (name.as_bytes()[2] - b'0') as u32;
                let (a, b) = (self.src(&o[1], K::F)?, self.src(&o[2], K::F)?);
                let comps: Vec<u32> = (0..n).collect();
                let (a, b) = if n < 4 {
                    (
                        self.shuffle(a, a, K::F, &comps),
                        self.shuffle(b, b, K::F, &comps),
                    )
                } else {
                    (a, b)
                };
                let f = self.scalar(K::F);
                let d = self.def(Op::Dot, f, &[a, b]);
                let r = self.splat(d, K::F);
                self.write(&o[0], r, sat)
            }
            "rsq" | "sqrt" | "frc" | "exp" | "log" | "round_ne" | "round_ni" | "round_pi"
            | "round_z" => {
                Self::ops(i, 2)?;
                let a = self.src(&o[1], K::F)?;
                let e = match name {
                    "rsq" => GLSL_RSQRT,
                    "sqrt" => GLSL_SQRT,
                    "frc" => GLSL_FRACT,
                    "exp" => GLSL_EXP2,
                    "log" => GLSL_LOG2,
                    "round_ne" => GLSL_ROUND_EVEN,
                    "round_ni" => GLSL_FLOOR,
                    "round_pi" => GLSL_CEIL,
                    _ => GLSL_TRUNC,
                };
                let r = self.ext(tf, e, &[a]);
                self.write(&o[0], r, sat)
            }
            "rcp" => {
                Self::ops(i, 2)?;
                let a = self.src(&o[1], K::F)?;
                let one = self.splat_const(K::F, 1f32.to_bits());
                let r = self.def(Op::FDiv, tf, &[one, a]);
                self.write(&o[0], r, sat)
            }
            "sincos" => {
                Self::ops(i, 3)?;
                let a = self.src(&o[2], K::F)?;
                if o[0].ty != ty::NULL {
                    let s = self.ext(tf, GLSL_SIN, &[a]);
                    self.write(&o[0], s, false)?;
                }
                if o[1].ty != ty::NULL {
                    let c = self.ext(tf, GLSL_COS, &[a]);
                    self.write(&o[1], c, false)?;
                }
                Ok(())
            }
            "deriv_rtx" | "deriv_rty" | "deriv_rtx_coarse" | "deriv_rty_coarse"
            | "deriv_rtx_fine" | "deriv_rty_fine" => {
                Self::ops(i, 2)?;
                if !self.pixel {
                    return un("derivative outside a pixel shader");
                }
                let a = self.src(&o[1], K::F)?;
                let (op, cap) = match name {
                    "deriv_rtx" => (Op::DPdx, false),
                    "deriv_rty" => (Op::DPdy, false),
                    "deriv_rtx_coarse" => (Op::DPdxCoarse, true),
                    "deriv_rty_coarse" => (Op::DPdyCoarse, true),
                    "deriv_rtx_fine" => (Op::DPdxFine, true),
                    _ => (Op::DPdyFine, true),
                };
                if cap {
                    self.m.capability(Capability::DerivativeControl);
                }
                let r = self.def(op, tf, &[a]);
                self.write(&o[0], r, sat)
            }
            "lt" | "ge" | "eq" | "ne" => {
                Self::ops(i, 3)?;
                let (a, b) = (self.src(&o[1], K::F)?, self.src(&o[2], K::F)?);
                let op = match name {
                    "lt" => Op::FOrdLessThan,
                    "ge" => Op::FOrdGreaterThanEqual,
                    "eq" => Op::FOrdEqual,
                    _ => Op::FUnordNotEqual,
                };
                let c = self.def(op, tb, &[a, b]);
                let r = self.mask_select(c);
                self.write(&o[0], r, false)
            }
            "ieq" | "ine" | "ilt" | "ige" | "ult" | "uge" => {
                Self::ops(i, 3)?;
                let k = if name.starts_with('u') { K::U } else { K::I };
                let (a, b) = (self.src(&o[1], k)?, self.src(&o[2], k)?);
                let op = match name {
                    "ieq" => Op::IEqual,
                    "ine" => Op::INotEqual,
                    "ilt" => Op::SLessThan,
                    "ige" => Op::SGreaterThanEqual,
                    "ult" => Op::ULessThan,
                    _ => Op::UGreaterThanEqual,
                };
                let c = self.def(op, tb, &[a, b]);
                let r = self.mask_select(c);
                self.write(&o[0], r, false)
            }
            "movc" => {
                Self::ops(i, 4)?;
                let c = self.src(&o[1], K::U)?;
                let z = self.splat_const(K::U, 0);
                let cb = self.def(Op::INotEqual, tb, &[c, z]);
                let (a, b) = (self.src(&o[2], K::F)?, self.src(&o[3], K::F)?);
                let r = self.def(Op::Select, tf, &[cb, a, b]);
                self.write(&o[0], r, sat)
            }
            "and" | "or" | "xor" | "iadd" | "imul" | "umul" => {
                // imul/umul with a null high half only
                let (d, a, b) = if matches!(name, "imul" | "umul") {
                    Self::ops(i, 4)?;
                    if o[0].ty != ty::NULL {
                        return un(format!("{name} with a high half"));
                    }
                    (&o[1], &o[2], &o[3])
                } else {
                    Self::ops(i, 3)?;
                    (&o[0], &o[1], &o[2])
                };
                let (x, y) = (self.src(a, K::U)?, self.src(b, K::U)?);
                let op = match name {
                    "and" => Op::BitwiseAnd,
                    "or" => Op::BitwiseOr,
                    "xor" => Op::BitwiseXor,
                    "iadd" => Op::IAdd,
                    _ => Op::IMul,
                };
                let r = self.def(op, tu, &[x, y]);
                self.write_k(d, r, K::U, false)
            }
            "not" | "ineg" => {
                Self::ops(i, 2)?;
                let a = self.src(&o[1], K::U)?;
                let r = self.def(if name == "not" { Op::Not } else { Op::SNegate }, tu, &[a]);
                self.write_k(&o[0], r, K::U, false)
            }
            "ishl" | "ishr" | "ushr" => {
                Self::ops(i, 3)?;
                let k = if name == "ishr" { K::I } else { K::U };
                let a = self.src(&o[1], k)?;
                let s = self.src(&o[2], K::U)?;
                let m31 = self.splat_const(K::U, 31);
                let s = self.def(Op::BitwiseAnd, tu, &[s, m31]);
                let (op, t) = match name {
                    "ishl" => (Op::ShiftLeftLogical, tu),
                    "ishr" => (Op::ShiftRightArithmetic, ti),
                    _ => (Op::ShiftRightLogical, tu),
                };
                let r = self.def(op, t, &[a, s]);
                self.write_k(&o[0], r, k, false)
            }
            "imax" | "imin" | "umax" | "umin" => {
                Self::ops(i, 3)?;
                let k = if name.starts_with('u') { K::U } else { K::I };
                let (a, b) = (self.src(&o[1], k)?, self.src(&o[2], k)?);
                let e = match name {
                    "imax" => GLSL_SMAX,
                    "imin" => GLSL_SMIN,
                    "umax" => GLSL_UMAX,
                    _ => GLSL_UMIN,
                };
                let t = self.vecty(k, 4);
                let r = self.ext(t, e, &[a, b]);
                self.write_k(&o[0], r, k, false)
            }
            "imad" | "umad" => {
                Self::ops(i, 4)?;
                let (x, y, z) = (
                    self.src(&o[1], K::U)?,
                    self.src(&o[2], K::U)?,
                    self.src(&o[3], K::U)?,
                );
                let m = self.def(Op::IMul, tu, &[x, y]);
                let r = self.def(Op::IAdd, tu, &[m, z]);
                self.write_k(&o[0], r, K::U, false)
            }
            "itof" | "utof" => {
                Self::ops(i, 2)?;
                let k = if name == "itof" { K::I } else { K::U };
                let a = self.src(&o[1], k)?;
                let r = self.def(
                    if k == K::I {
                        Op::ConvertSToF
                    } else {
                        Op::ConvertUToF
                    },
                    tf,
                    &[a],
                );
                self.write(&o[0], r, false)
            }
            "ftoi" | "ftou" => {
                Self::ops(i, 2)?;
                let a = self.src(&o[1], K::F)?;
                let (op, k, t) = if name == "ftoi" {
                    (Op::ConvertFToS, K::I, ti)
                } else {
                    (Op::ConvertFToU, K::U, tu)
                };
                let r = self.def(op, t, &[a]);
                self.write_k(&o[0], r, k, false)
            }
            n => un(format!("opcode {n}")),
        }
    }

    // ------------------------------------------------------------------ textures

    fn coord_comps(dim: u32, arrayed: bool) -> u32 {
        (match dim {
            1 | 2 | 7 => 1,
            3 | 4 | 8 | 9 => 2,
            _ => 3,
        }) + arrayed as u32
    }

    /// `ConstOffset` from the sample-controls extended token (`(u, v, w)` signed 4 bits).
    fn offset(&mut self, i: &Inst, comps: u32) -> Option<u32> {
        let e = i.ext.iter().find(|e| *e & 0x3f == 1)?;
        let sx = |v: u32| (((v & 0xf) << 28) as i32 >> 28) as u32;
        let vals = [sx(e >> 9), sx(e >> 13), sx(e >> 17)];
        if vals.iter().all(|v| *v == 0) {
            return None;
        }
        let parts: Vec<u32> = vals[..comps as usize]
            .iter()
            .map(|&v| self.const_bits(K::I, v))
            .collect();
        let t = self.vecty(K::I, comps);
        Some(if comps == 1 {
            parts[0]
        } else {
            self.m.global(Op::ConstantComposite, Some(t), &parts)
        })
    }

    fn sample(&mut self, i: &Inst) -> R<()> {
        let name = i.name().unwrap_or("");
        let o = &i.operands;
        let extra = match name {
            "sample" | "gather4" => 0,
            "sample_d" => 2,
            _ => 1,
        };
        Self::ops(i, 4 + extra)?;
        let (Some(treg), Some(sreg)) = (o[2].reg(), o[3].reg()) else {
            return un("sample resource");
        };
        let Some(tex) = self.texs.get(&treg) else {
            return un("undeclared texture");
        };
        let (tvar, dim, arrayed, ret) = (tex.var, tex.dim, tex.arrayed, tex.ret);
        let Some(&svar) = self.samplers.get(&sreg) else {
            return un("undeclared sampler");
        };
        if dim == 1 {
            return un("sample of a buffer");
        }
        let n = Self::coord_comps(dim, arrayed);
        let ac = self.src(&o[1], K::F)?;
        let coord = if n == 1 {
            self.extract(ac, K::F, 0)
        } else {
            let c: Vec<u32> = (0..n).collect();
            self.shuffle(ac, ac, K::F, &c)
        };
        let img_ty = match self.m_image_type(tvar) {
            Some(t) => t,
            None => return un("image type"),
        };
        let st = self.m.global(Op::TypeSampledImage, None, &[img_ty]);
        let img = self.def(Op::Load, img_ty, &[tvar]);
        let sty = self.m.global(Op::TypeSampler, None, &[]);
        let samp = self.def(Op::Load, sty, &[svar]);
        let si = self.def(Op::SampledImage, st, &[img, samp]);
        let tf = self.vecty(K::F, 4);
        let tfs = self.scalar(K::F);
        let off_comps = match dim {
            2 | 7 => 1,
            5 => 3,
            6 | 10 => 0,
            _ => 2,
        };
        let off = if off_comps > 0 {
            self.offset(i, off_comps)
        } else {
            None
        };
        let mut args = vec![si, coord];
        let mut mask = 0u32;
        let mut tail: Vec<u32> = Vec::new();
        let zero = self.cf(0.0);
        let mut explicit = !self.pixel;
        let mut dref = None;
        match name {
            "sample_l" => {
                tail.push(self.src_scalar(&o[4], K::F)?);
                mask |= 2;
                explicit = true;
            }
            "sample_b" => {
                tail.push(self.src_scalar(&o[4], K::F)?);
                mask |= 1;
            }
            "sample_d" => {
                let n3 = n - arrayed as u32;
                let (dx, dy) = (self.src(&o[4], K::F)?, self.src(&o[5], K::F)?);
                let cut = |s: &mut Self, v: u32| {
                    if n3 == 1 {
                        s.extract(v, K::F, 0)
                    } else {
                        let c: Vec<u32> = (0..n3).collect();
                        s.shuffle(v, v, K::F, &c)
                    }
                };
                tail.push(cut(self, dx));
                tail.push(cut(self, dy));
                mask |= 4;
                explicit = true;
            }
            "sample_c" | "sample_c_lz" => {
                dref = Some(self.src_scalar(&o[4], K::F)?);
                if name == "sample_c_lz" {
                    explicit = true;
                }
            }
            _ => {}
        }
        if explicit && mask & 6 == 0 {
            // a vertex shader or `_lz`: base level
            tail.insert(0, zero);
            mask |= 2;
        }
        // image operands in bit order: Bias, Lod, Grad, ConstOffset
        if let Some(c) = off {
            tail.push(c);
            mask |= 8;
        }
        if name == "gather4" {
            self.m.capability(Capability::Shader);
            let comp = match o[3].select {
                Select::Scalar(c) => c as u32,
                _ => 0,
            };
            let cc = self.cu(comp);
            let mut v = vec![si, coord, cc];
            if mask != 0 {
                v.push(mask);
                v.extend(tail);
            }
            let r = self.def(Op::ImageGather, tf, &v);
            let r = self.bitcast(r, K::F, K::F, 4);
            let r = self.swizzle_result(r, &o[2]);
            return self.write(&o[0], r, i.saturate());
        }
        let r = if let Some(d) = dref {
            let op = if explicit {
                Op::ImageSampleDrefExplicitLod
            } else {
                Op::ImageSampleDrefImplicitLod
            };
            args.push(d);
            if mask != 0 {
                args.push(mask);
                args.extend(tail);
            }
            let s = self.def(op, tfs, &args);
            self.splat(s, K::F)
        } else {
            let op = if explicit {
                Op::ImageSampleExplicitLod
            } else {
                Op::ImageSampleImplicitLod
            };
            if mask != 0 {
                args.push(mask);
                args.extend(tail);
            }
            let rt = self.vec_of(ret);
            let r = self.def(op, rt, &args);
            // integer textures return integer bits
            self.bitcast(r, ret, K::F, 4)
        };
        let r = self.swizzle_result(r, &o[2]);
        self.write(&o[0], r, i.saturate())
    }

    fn vec_of(&mut self, k: K) -> u32 {
        self.vecty(k, 4)
    }

    fn m_image_type(&mut self, var: u32) -> Option<u32> {
        // the image type is the pointee of the variable's pointer; recorded at declaration
        self.img_types.get(&var).copied()
    }

    fn swizzle_result(&mut self, r: u32, res: &Operand) -> u32 {
        match res.select {
            Select::Swizzle(w) if w != [0, 1, 2, 3] => {
                let c: Vec<u32> = w.iter().map(|&x| x as u32).collect();
                self.shuffle(r, r, K::F, &c)
            }
            _ => r,
        }
    }

    fn load_texel(&mut self, i: &Inst) -> R<()> {
        let o = &i.operands;
        Self::ops(i, 3)?;
        let Some(treg) = o[2].reg() else {
            return un("ld resource");
        };
        let Some(tex) = self.texs.get(&treg) else {
            return un("undeclared texture");
        };
        let (tvar, dim, arrayed, ret) = (tex.var, tex.dim, tex.arrayed, tex.ret);
        let img_ty = match self.m_image_type(tvar) {
            Some(t) => t,
            None => return un("image type"),
        };
        let n = Self::coord_comps(dim, arrayed);
        let ac = self.src(&o[1], K::I)?;
        let coord = if n == 1 {
            self.extract(ac, K::I, 0)
        } else {
            let c: Vec<u32> = (0..n).collect();
            self.shuffle(ac, ac, K::I, &c)
        };
        let img = self.def(Op::Load, img_ty, &[tvar]);
        let mut args = vec![img, coord];
        if dim != 1 {
            let lod = self.extract(ac, K::I, n);
            args.push(2);
            args.push(lod);
        }
        let t = self.vecty(ret, 4);
        let r = self.def(Op::ImageFetch, t, &args);
        let r = self.bitcast(r, ret, K::F, 4);
        let r = self.swizzle_result(r, &o[2]);
        self.write(&o[0], r, false)
    }

    // ------------------------------------------------------------------ control flow

    fn epilogue(&mut self) {
        let v4f = self.vecty(K::F, 4);
        let mut regs: Vec<u32> = self.outputs.keys().copied().collect();
        regs.sort_unstable();
        for r in regs {
            let (shadow, var, kind) = {
                let o = &self.outputs[&r];
                (o.shadow, o.var, o.kind)
            };
            let v = self.def(Op::Load, v4f, &[shadow]);
            let v = match kind {
                OutKind::Vec(k) => self.bitcast(v, K::F, k, 4),
                OutKind::Position => v,
                OutKind::Scalar(k) => {
                    let x = self.extract(v, K::F, 0);
                    self.bitcast(x, K::F, k, 1)
                }
            };
            self.push(Op::Store, &[var, v]);
        }
        if let (Some(s), Some(var)) = (self.depth_shadow, self.depth_var) {
            let v = self.def(Op::Load, v4f, &[s]);
            let x = self.extract(v, K::F, 0);
            self.push(Op::Store, &[var, x]);
        }
    }

    fn control(&mut self, i: &Inst) -> R<bool> {
        let name = i.name().unwrap_or("");
        match name {
            "if" => {
                Self::ops(i, 1)?;
                let c = self.cond(i, &i.operands[0])?;
                let (then, els, merge) = (self.m.id(), self.m.id(), self.m.id());
                self.push(Op::SelectionMerge, &[merge, 0]);
                self.terminate(Op::BranchConditional, &[c, then, els]);
                self.label(then);
                self.frames.push(Frame::If {
                    merge,
                    els,
                    has_else: false,
                });
            }
            "else" => {
                let Some(Frame::If {
                    merge,
                    els,
                    has_else,
                }) = self.frames.last_mut()
                else {
                    return un("else without if");
                };
                *has_else = true;
                let (merge, els) = (*merge, *els);
                if !self.term {
                    self.terminate(Op::Branch, &[merge]);
                }
                self.label(els);
            }
            "endif" => {
                let Some(Frame::If {
                    merge,
                    els,
                    has_else,
                }) = self.frames.pop()
                else {
                    return un("endif without if");
                };
                if !self.term {
                    self.terminate(Op::Branch, &[merge]);
                }
                if !has_else {
                    self.label(els);
                    self.terminate(Op::Branch, &[merge]);
                }
                self.label(merge);
            }
            "loop" => {
                let (head, body, cont, merge) =
                    (self.m.id(), self.m.id(), self.m.id(), self.m.id());
                self.terminate(Op::Branch, &[head]);
                self.label(head);
                self.push(Op::LoopMerge, &[merge, cont, 0]);
                self.terminate(Op::Branch, &[body]);
                self.label(body);
                self.frames.push(Frame::Loop { merge, cont });
                self.loop_heads.push(head);
            }
            "endloop" => {
                let Some(Frame::Loop { merge, cont }) = self.frames.pop() else {
                    return un("endloop without loop");
                };
                let head = self.loop_heads.pop().unwrap_or(0);
                if !self.term {
                    self.terminate(Op::Branch, &[cont]);
                }
                self.label(cont);
                self.terminate(Op::Branch, &[head]);
                self.label(merge);
            }
            "break" | "continue" | "breakc" | "continuec" => {
                let Some((merge, cont)) = self.frames.iter().rev().find_map(|f| match f {
                    Frame::Loop { merge, cont } => Some((*merge, *cont)),
                    _ => None,
                }) else {
                    return un(format!("{name} outside a loop (switch)"));
                };
                let target = if name.starts_with("break") {
                    merge
                } else {
                    cont
                };
                if name.ends_with('c') {
                    Self::ops(i, 1)?;
                    let c = self.cond(i, &i.operands[0])?;
                    let (then, after) = (self.m.id(), self.m.id());
                    self.push(Op::SelectionMerge, &[after, 0]);
                    self.terminate(Op::BranchConditional, &[c, then, after]);
                    self.label(then);
                    self.terminate(Op::Branch, &[target]);
                    self.label(after);
                } else {
                    self.terminate(Op::Branch, &[target]);
                }
            }
            "ret" | "retc" => {
                if name == "retc" {
                    Self::ops(i, 1)?;
                    let c = self.cond(i, &i.operands[0])?;
                    let (then, after) = (self.m.id(), self.m.id());
                    self.push(Op::SelectionMerge, &[after, 0]);
                    self.terminate(Op::BranchConditional, &[c, then, after]);
                    self.label(then);
                    self.epilogue();
                    self.terminate(Op::Return, &[]);
                    self.label(after);
                } else if self.frames.is_empty() {
                    return Ok(true);
                } else {
                    self.epilogue();
                    self.terminate(Op::Return, &[]);
                }
            }
            "discard" => {
                if !self.pixel {
                    return un("discard in a vertex shader");
                }
                Self::ops(i, 1)?;
                let c = self.cond(i, &i.operands[0])?;
                let (then, after) = (self.m.id(), self.m.id());
                self.push(Op::SelectionMerge, &[after, 0]);
                self.terminate(Op::BranchConditional, &[c, then, after]);
                self.label(then);
                self.terminate(Op::Kill, &[]);
                self.label(after);
            }
            n => return un(format!("opcode {n}")),
        }
        Ok(false)
    }

    fn run(&mut self) -> R<Vec<u32>> {
        let void = self.m.global(Op::TypeVoid, None, &[]);
        let fnty = self.m.global(Op::TypeFunction, None, &[void]);
        let fid = self.m.id();
        let entry = self.m.id();
        self.code.extend(inst(Op::Label, &[entry]));
        let prog = self.prog;
        let mut finished = false;
        for i in &prog.insts {
            if !i.valid {
                return un("undecoded instruction");
            }
            let Some(name) = i.name() else {
                return un(format!("unknown opcode {}", i.opcode));
            };
            match name {
                "dcl_globalFlags" | "nop" | "dcl_index_range" => {}
                "dcl_temps" => self.declare_temps(i.imm.first().copied().unwrap_or(0)),
                "dcl_indexableTemp" => self.declare_indexable(i)?,
                "customdata" => {
                    if i.control == 3 {
                        self.declare_icb(i)?;
                    }
                }
                "dcl_input" | "dcl_input_ps" | "dcl_input_siv" | "dcl_input_sgv"
                | "dcl_input_ps_siv" | "dcl_input_ps_sgv" => self.declare_input(i)?,
                "dcl_output" | "dcl_output_siv" | "dcl_output_sgv" => self.declare_output(i)?,
                "dcl_constantbuffer" => self.declare_cbuffer(i)?,
                "dcl_resource" => self.declare_resource(i)?,
                "dcl_sampler" => self.declare_sampler(i)?,
                "sample" | "sample_l" | "sample_b" | "sample_d" | "sample_c" | "sample_c_lz"
                | "gather4" => self.sample(i)?,
                "ld" => self.load_texel(i)?,
                "if" | "else" | "endif" | "loop" | "endloop" | "break" | "breakc" | "continue"
                | "continuec" | "ret" | "retc" | "discard" => {
                    if self.control(i)? {
                        finished = true;
                        break;
                    }
                }
                n if n.starts_with("dcl_") => return un(format!("declaration {n}")),
                _ => self.alu(i)?,
            }
        }
        let _ = finished;
        if !self.term {
            self.epilogue();
            self.terminate(Op::Return, &[]);
        }
        if !self.frames.is_empty() {
            return un("unbalanced control flow");
        }
        let mut f = Vec::new();
        f.extend(inst(Op::Function, &[void, fid, 0, fnty]));
        f.extend(std::mem::take(&mut self.code));
        f.extend(inst(Op::FunctionEnd, &[]));
        self.m.add_function(&f);
        let model = if self.pixel {
            ExecutionModel::Fragment
        } else {
            ExecutionModel::Vertex
        };
        let iface = self.iface.clone();
        self.m.entry_point(model, fid, "main", &iface);
        if self.pixel {
            self.m.exec_mode(fid, ExecutionMode::OriginUpperLeft, &[]);
            if self.depth_var.is_some() {
                self.m.exec_mode(fid, ExecutionMode::DepthReplacing, &[]);
            }
        }
        let m = std::mem::take(&mut self.m);
        Ok(m.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::super::container::{build, parse};
    use super::super::decode::{build::*, decode};
    use super::*;

    /// Translates a hand-built program; validates it with `spirv-val` when the tool exists.
    fn run(kind: u32, major: u32, insts: &[Vec<u32>]) -> R<Vec<u32>> {
        let blob = build(&[(b"SHEX", shex(kind, major, insts))]);
        let c = parse(&blob).unwrap();
        let p = decode(c.program().unwrap()).unwrap();
        let w = translate(&c, &p)?;
        assert_eq!(w[0], spirv::MAGIC_NUMBER);
        let path = std::env::temp_dir().join(format!(
            "nativ64-dxbc-test-{}-{}.spv",
            std::process::id(),
            w.len()
        ));
        let bytes: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        std::fs::write(&path, bytes).unwrap();
        if let Ok(o) = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.2"])
            .arg(&path)
            .output()
        {
            assert!(
                o.status.success(),
                "spirv-val: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        }
        let _ = std::fs::remove_file(&path);
        Ok(w)
    }

    fn vs_head() -> Vec<Vec<u32>> {
        vec![
            op(89, 0, &[&swz(8, [0, 1, 2, 3], &[0, 4])], &[]),
            op(95, 0, &[&mask(1, 0xf, &[0])], &[]),
            op(103, 0, &[&mask(2, 0xf, &[0])], &[1]),
            op(101, 0, &[&mask(2, 0xf, &[1])], &[]),
            op(104, 0, &[], &[2]),
        ]
    }

    #[test]
    fn vertex_arithmetic_and_masks() {
        let mut p = vs_head();
        p.extend([
            // mul r0.xyzw, v0.xxxx, cb0[0].xyzw
            op(
                56,
                0,
                &[
                    &mask(0, 0xf, &[0]),
                    &swz(1, [0; 4], &[0]),
                    &swz(8, [0, 1, 2, 3], &[0, 0]),
                ],
                &[],
            ),
            // mad_sat r1.xy, r0.xyzw, cb0[1].xyzw, -cb0[2].xyzw (neg via extended token)
            op(
                50,
                1 << 2,
                &[
                    &mask(0, 0b11, &[1]),
                    &swz(0, [0, 1, 2, 3], &[0]),
                    &swz(8, [0, 1, 2, 3], &[0, 1]),
                    &{
                        let mut v = swz(8, [0, 1, 2, 3], &[0, 2]);
                        v[0] |= 1 << 31;
                        v.insert(1, 1 | 1 << 6);
                        v
                    },
                ],
                &[],
            ),
            // dp3 r0.w, r0.xyzw, r1.xyzw ; rsq r0.x, |r0.w|
            op(
                16,
                0,
                &[
                    &mask(0, 0b1000, &[0]),
                    &swz(0, [0, 1, 2, 3], &[0]),
                    &swz(0, [0, 1, 2, 3], &[1]),
                ],
                &[],
            ),
            op(68, 0, &[&mask(0, 1, &[0]), &swz(0, [3; 4], &[0])], &[]),
            op(
                54,
                0,
                &[&mask(2, 0xf, &[0]), &swz(0, [0, 1, 2, 3], &[0])],
                &[],
            ),
            op(
                54,
                0,
                &[&mask(2, 0xf, &[1]), &swz(0, [0, 1, 2, 3], &[1])],
                &[],
            ),
            op(62, 0, &[], &[]),
        ]);
        run(1, 5, &p).unwrap();
    }

    #[test]
    fn integer_ops_compare_and_movc() {
        let mut p = vs_head();
        p.extend([
            // ftou r0.x, v0.x ; ishl r0.y, r0.x, l(3) ; ult r0.z, r0.y, l(5) ; movc r0.w, r0.z, v0.x, l(2.0)
            op(28, 0, &[&mask(0, 1, &[0]), &swz(1, [0; 4], &[0])], &[]),
            op(
                41,
                0,
                &[&mask(0, 2, &[0]), &swz(0, [0; 4], &[0]), &[1 | 4 << 12, 3]],
                &[],
            ),
            op(
                79,
                0,
                &[&mask(0, 4, &[0]), &swz(0, [1; 4], &[0]), &[1 | 4 << 12, 5]],
                &[],
            ),
            op(
                55,
                0,
                &[
                    &mask(0, 8, &[0]),
                    &swz(0, [2; 4], &[0]),
                    &swz(1, [0; 4], &[0]),
                    &[1 | 4 << 12, 0x4000_0000],
                ],
                &[],
            ),
            op(
                54,
                0,
                &[&mask(2, 0xf, &[0]), &swz(0, [0, 1, 2, 3], &[0])],
                &[],
            ),
            op(62, 0, &[], &[]),
        ]);
        run(1, 4, &p).unwrap();
    }

    #[test]
    fn pixel_sample_and_discard() {
        let p = vec![
            op(98, 2, &[&mask(1, 0xf, &[1])], &[]),
            op(88, 3, &[&mask(7, 0xf, &[0])], &[0x5555]),
            op(90, 0, &[&mask(6, 0, &[0])], &[]),
            op(101, 0, &[&mask(2, 0xf, &[0])], &[]),
            op(104, 0, &[], &[1]),
            // sample r0.xyzw, v1.xyxx, t0.zyxw, s0
            op(
                69,
                0,
                &[
                    &mask(0, 0xf, &[0]),
                    &swz(1, [0, 1, 0, 0], &[1]),
                    &swz(7, [2, 1, 0, 3], &[0]),
                    &swz(6, [0; 4], &[0]),
                ],
                &[],
            ),
            // discard_nz r0.w
            op(13, 1 << 7, &[&swz(0, [3; 4], &[0])], &[]),
            op(
                54,
                0,
                &[&mask(2, 0xf, &[0]), &swz(0, [0, 1, 2, 3], &[0])],
                &[],
            ),
            op(62, 0, &[], &[]),
        ];
        run(0, 5, &p).unwrap();
    }

    #[test]
    fn if_else_loop_break() {
        let mut p = vs_head();
        let s = |r| swz(0, [0; 4], &[r]);
        p.extend([
            op(
                54,
                0,
                &[&mask(0, 0xf, &[0]), &swz(1, [0, 1, 2, 3], &[0])],
                &[],
            ),
            op(31, 1 << 7, &[&s(0)], &[]),
            op(54, 0, &[&mask(0, 1, &[1]), &s(0)], &[]),
            op(18, 0, &[], &[]),
            op(54, 0, &[&mask(0, 1, &[1]), &s(1)], &[]),
            op(21, 0, &[], &[]),
            op(48, 0, &[], &[]),
            op(3, 1 << 7, &[&s(1)], &[]),
            op(0, 0, &[&mask(0, 1, &[1]), &s(1), &s(0)], &[]),
            op(22, 0, &[], &[]),
            op(
                54,
                0,
                &[&mask(2, 0xf, &[0]), &swz(0, [0, 1, 2, 3], &[1])],
                &[],
            ),
            op(
                54,
                0,
                &[&mask(2, 0xf, &[1]), &swz(0, [0, 1, 2, 3], &[0])],
                &[],
            ),
            op(62, 0, &[], &[]),
        ]);
        run(1, 5, &p).unwrap();
    }

    #[test]
    fn layer_output() {
        let p = vec![
            op(95, 0, &[&mask(1, 0xf, &[0])], &[]),
            op(103, 0, &[&mask(2, 0xf, &[0])], &[1]),
            op(103, 0, &[&mask(2, 0x1, &[1])], &[4]),
            op(
                54,
                0,
                &[&mask(2, 0xf, &[0]), &swz(1, [0, 1, 2, 3], &[0])],
                &[],
            ),
            op(54, 0, &[&mask(2, 0x1, &[1]), &swz(1, [0; 4], &[0])], &[]),
            op(62, 0, &[], &[]),
        ];
        run(1, 5, &p).unwrap();
    }

    #[test]
    fn refuses_what_it_cannot_do() {
        let e = run(5, 5, &[op(62, 0, &[], &[])]).unwrap_err();
        assert_eq!(e.0, "stage cs");
        let e = run(1, 5, &[op(76, 0, &[&swz(0, [0; 4], &[0])], &[])]).unwrap_err();
        assert_eq!(e.0, "opcode switch");
    }
}
