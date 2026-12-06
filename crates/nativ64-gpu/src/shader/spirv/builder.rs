//! Our own SPIR-V module builder over the `spirv` crate's enums: the logical sections in
//! order, types and constants deduplicated by key, ids, and `finish()` to words.

use crate::fx::{HashMap, HashSet};

use spirv::{AddressingModel, Capability, MemoryModel, Op, StorageClass};

/// The version word of SPIR-V 1.5 (Vulkan 1.2).
const VERSION_1_5: u32 = 0x0001_0500;

/// One instruction's words: `(word count << 16) | opcode`, then the operands.
pub fn inst(op: Op, operands: &[u32]) -> Vec<u32> {
    inst_raw(op as u32, operands)
}

/// An instruction whose opcode this crate's `spirv` bindings do not name (an extension op).
pub fn inst_raw(opcode: u32, operands: &[u32]) -> Vec<u32> {
    let mut v = Vec::with_capacity(operands.len() + 1);
    v.push(((operands.len() as u32 + 1) << 16) | opcode);
    v.extend_from_slice(operands);
    v
}

/// A string literal as operand words (UTF-8, NUL-terminated, padded).
pub fn string_words(s: &str) -> Vec<u32> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    bytes
        .chunks(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// A module under construction.
pub struct Module {
    next_id: u32,
    caps: Vec<u32>,
    exts: Vec<String>,
    imports: Vec<Vec<u32>>,
    addressing: AddressingModel,
    memory: MemoryModel,
    entry_points: Vec<Vec<u32>>,
    exec_modes: Vec<Vec<u32>>,
    names: Vec<Vec<u32>>,
    annotations: Vec<Vec<u32>>,
    /// Types, constants and global variables, in dependency order.
    globals: Vec<Vec<u32>>,
    functions: Vec<u32>,
    keys: HashMap<Vec<u32>, u32>,
    /// Variables reached only by direct loads and stores (`Private` and `Function`).
    plain: HashSet<u32>,
}

impl Default for Module {
    fn default() -> Self {
        Self::new()
    }
}

impl Module {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            caps: Vec::new(),
            exts: Vec::new(),
            imports: Vec::new(),
            addressing: AddressingModel::Logical,
            memory: MemoryModel::GLSL450,
            entry_points: Vec::new(),
            exec_modes: Vec::new(),
            names: Vec::new(),
            annotations: Vec::new(),
            globals: Vec::new(),
            functions: Vec::new(),
            keys: HashMap::default(),
            plain: HashSet::default(),
        }
    }

    pub fn id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn capability(&mut self, c: Capability) {
        if !self.caps.contains(&(c as u32)) {
            self.caps.push(c as u32);
        }
    }

    /// `OpExtension`, once per name.
    pub fn extension(&mut self, name: &str) {
        if !self.exts.iter().any(|e| e == name) {
            self.exts.push(name.to_string());
        }
    }

    pub fn set_model(&mut self, a: AddressingModel, m: MemoryModel) {
        self.addressing = a;
        self.memory = m;
    }

    /// `OpExtInstImport`, once per set name.
    pub fn ext_import(&mut self, name: &str) -> u32 {
        let mut key = vec![u32::MAX - 1];
        key.extend(string_words(name));
        if let Some(&id) = self.keys.get(&key) {
            return id;
        }
        let id = self.id();
        let mut ops = vec![id];
        ops.extend(string_words(name));
        self.imports.push(inst(Op::ExtInstImport, &ops));
        self.keys.insert(key, id);
        id
    }

    pub fn entry_point(&mut self, model: spirv::ExecutionModel, f: u32, name: &str, iface: &[u32]) {
        let mut ops = vec![model as u32, f];
        ops.extend(string_words(name));
        ops.extend_from_slice(iface);
        self.entry_points.push(inst(Op::EntryPoint, &ops));
    }

    pub fn exec_mode(&mut self, f: u32, mode: spirv::ExecutionMode, args: &[u32]) {
        let mut ops = vec![f, mode as u32];
        ops.extend_from_slice(args);
        self.exec_modes.push(inst(Op::ExecutionMode, &ops));
    }

    pub fn name(&mut self, id: u32, name: &str) {
        let mut ops = vec![id];
        ops.extend(string_words(name));
        self.names.push(inst(Op::Name, &ops));
    }

    pub fn decorate(&mut self, target: u32, d: spirv::Decoration, args: &[u32]) {
        let mut ops = vec![target, d as u32];
        ops.extend_from_slice(args);
        self.annotations.push(inst(Op::Decorate, &ops));
    }

    pub fn member_decorate(&mut self, st: u32, member: u32, d: spirv::Decoration, args: &[u32]) {
        let mut ops = vec![st, member, d as u32];
        ops.extend_from_slice(args);
        self.annotations.push(inst(Op::MemberDecorate, &ops));
    }

    /// A type or constant with a result id (and optional result type), deduplicated by
    /// `(op, type, operands)`.
    pub fn global(&mut self, op: Op, ty: Option<u32>, operands: &[u32]) -> u32 {
        let mut key = vec![op as u32, ty.unwrap_or(0)];
        key.extend_from_slice(operands);
        if let Some(&id) = self.keys.get(&key) {
            return id;
        }
        let id = self.id();
        let mut ops: Vec<u32> = ty.into_iter().collect();
        ops.push(id);
        ops.extend_from_slice(operands);
        self.globals.push(inst(op, &ops));
        self.keys.insert(key, id);
        id
    }

    /// A fresh, never deduplicated array type. Layout decorations belong to the type: a
    /// Private or Workgroup array must not share the ArrayStride decoration of an otherwise
    /// identical buffer-layout array.
    pub fn fresh_array(&mut self, element: u32, len: u32) -> u32 {
        let id = self.id();
        self.globals.push(inst(Op::TypeArray, &[id, element, len]));
        id
    }

    /// A global `OpVariable` (never deduplicated).
    pub fn global_var(&mut self, ptr_ty: u32, class: StorageClass, init: Option<u32>) -> u32 {
        let id = self.id();
        if class == StorageClass::Private {
            self.mark_plain(id);
        }
        let mut ops = vec![ptr_ty, id, class as u32];
        ops.extend(init);
        self.globals.push(inst(Op::Variable, &ops));
        id
    }

    /// Records `id` as a variable only direct loads and stores reach.
    pub fn mark_plain(&mut self, id: u32) {
        self.plain.insert(id);
    }

    pub fn is_plain(&self, id: u32) -> bool {
        self.plain.contains(&id)
    }

    /// Appends a finished function (`OpFunction` .. `OpFunctionEnd`).
    pub fn add_function(&mut self, words: &[u32]) {
        self.functions.extend_from_slice(words);
    }

    pub(super) fn function_words(&self) -> usize {
        self.functions.len()
    }

    /// A lower bound on the finished module's size while a function is still being
    /// emitted. Dead values can make a raw prefix much larger than the final module:
    /// count only what the same cleanup as `finish` retains. Appending instructions
    /// can keep more values alive, but cannot remove any of these retained words.
    pub(super) fn retained_function_words(&self, body: &[u32]) -> usize {
        let mut prefix = Self::new();
        prefix.next_id = self.next_id;
        prefix.imports.clone_from(&self.imports);
        prefix.add_function(&self.functions);
        prefix.add_function(body);
        prefix.eliminate_dead_values();
        prefix.functions.len()
    }

    /// Removes the side-effect-free instructions of the function bodies whose result nothing
    /// reads, until none is left, with the debug names and decorations that targeted them.
    /// Every operand word counts as a possible id (literals too), which can only keep more.
    fn eliminate_dead_values(&mut self) {
        let glsl = self.imports.iter().find_map(|i| {
            let name = string_words("GLSL.std.450");
            (i[0] & 0xffff == Op::ExtInstImport as u32 && i[2..] == name[..]).then(|| i[1])
        });
        let pure = pure_table();
        let w = &self.functions;
        let bound = self.next_id as usize;
        let mut starts = Vec::new();
        let mut at = 0;
        while at < w.len() {
            starts.push(at as u32);
            at += ((w[at] >> 16) as usize).max(1);
        }
        let removable = |s: usize| -> bool {
            let (op, len) = ((w[s] & 0xffff) as usize, (w[s] >> 16) as usize);
            if op >= pure.len() || !pure[op] || len < 3 {
                return false;
            }
            if op == Op::Load as usize {
                // MemoryAccess Volatile is bit 0 of the operand
                return len < 5 || w[s + 4] & 1 == 0;
            }
            if op == Op::ExtInst as usize {
                return len >= 5 && Some(w[s + 3]) == glsl;
            }
            true
        };
        let mut uses = vec![0u32; bound];
        let mut def = vec![u32::MAX; bound];
        let mut can = vec![false; starts.len()];
        for (k, &s) in starts.iter().enumerate() {
            let s = s as usize;
            let len = ((w[s] >> 16) as usize).max(1);
            can[k] = removable(s);
            if can[k] {
                def[w[s + 2] as usize] = k as u32;
            }
            for (j, &x) in w[s + 1..s + len].iter().enumerate() {
                if !(can[k] && j == 1) && (x as usize) < bound {
                    uses[x as usize] += 1;
                }
            }
        }
        let mut gone = vec![false; starts.len()];
        let mut dead_ids = vec![false; bound];
        let mut work: Vec<u32> = (0..starts.len() as u32)
            .filter(|&k| can[k as usize] && uses[w[starts[k as usize] as usize + 2] as usize] == 0)
            .collect();
        let mut any = false;
        while let Some(k) = work.pop() {
            let s = starts[k as usize] as usize;
            let len = (w[s] >> 16) as usize;
            gone[k as usize] = true;
            dead_ids[w[s + 2] as usize] = true;
            any = true;
            for (j, &x) in w[s + 1..s + len].iter().enumerate() {
                if j == 1 || x as usize >= bound {
                    continue;
                }
                uses[x as usize] -= 1;
                let d = def[x as usize];
                if uses[x as usize] == 0 && d != u32::MAX && !gone[d as usize] {
                    work.push(d);
                }
            }
        }
        if !any {
            return;
        }
        let mut out = Vec::with_capacity(w.len());
        for (k, &s) in starts.iter().enumerate() {
            if !gone[k] {
                let s = s as usize;
                out.extend_from_slice(&w[s..s + ((w[s] >> 16) as usize).max(1)]);
            }
        }
        self.functions = out;
        let target_dead = |i: &Vec<u32>| {
            let op = i[0] & 0xffff;
            let debug_or_decoration = [
                Op::Name as u32,
                Op::MemberName as u32,
                Op::Decorate as u32,
                Op::MemberDecorate as u32,
                Op::DecorateString as u32,
                Op::MemberDecorateString as u32,
            ];
            debug_or_decoration.contains(&op) && dead_ids.get(i[1] as usize) == Some(&true)
        };
        self.names.retain(|i| !target_dead(i));
        self.annotations.retain(|i| !target_dead(i));
    }

    pub fn finish(mut self) -> Vec<u32> {
        self.eliminate_dead_values();
        let mut out = vec![spirv::MAGIC_NUMBER, VERSION_1_5, 0, self.next_id, 0];
        for c in &self.caps {
            out.extend(inst(Op::Capability, &[*c]));
        }
        for e in &self.exts {
            out.extend(inst(Op::Extension, &string_words(e)));
        }
        for i in &self.imports {
            out.extend(i);
        }
        out.extend(inst(
            Op::MemoryModel,
            &[self.addressing as u32, self.memory as u32],
        ));
        for sec in [
            &self.entry_points,
            &self.exec_modes,
            &self.names,
            &self.annotations,
            &self.globals,
        ] {
            for i in sec {
                out.extend(i);
            }
        }
        out.extend(self.functions);
        out
    }
}

/// The instructions without side effects, `[type, result, operands..]` each, that
/// [`Module::eliminate_dead_values`] may drop when their result is unused.
pub(crate) const PURE_OPS: &[Op] = &[
    Op::Load,
    Op::AccessChain,
    Op::InBoundsAccessChain,
    Op::ConvertUToPtr,
    Op::Bitcast,
    Op::UConvert,
    Op::SConvert,
    Op::FConvert,
    Op::ConvertFToU,
    Op::ConvertFToS,
    Op::ConvertSToF,
    Op::ConvertUToF,
    Op::SNegate,
    Op::FNegate,
    Op::IAdd,
    Op::FAdd,
    Op::ISub,
    Op::FSub,
    Op::IMul,
    Op::FMul,
    Op::UDiv,
    Op::SDiv,
    Op::FDiv,
    Op::UMod,
    Op::SRem,
    Op::SMod,
    Op::FRem,
    Op::FMod,
    Op::VectorTimesScalar,
    Op::Not,
    Op::BitwiseOr,
    Op::BitwiseXor,
    Op::BitwiseAnd,
    Op::ShiftRightLogical,
    Op::ShiftRightArithmetic,
    Op::ShiftLeftLogical,
    Op::IEqual,
    Op::INotEqual,
    Op::UGreaterThan,
    Op::SGreaterThan,
    Op::UGreaterThanEqual,
    Op::SGreaterThanEqual,
    Op::ULessThan,
    Op::SLessThan,
    Op::ULessThanEqual,
    Op::SLessThanEqual,
    Op::FOrdEqual,
    Op::FUnordEqual,
    Op::FOrdNotEqual,
    Op::FUnordNotEqual,
    Op::FOrdLessThan,
    Op::FUnordLessThan,
    Op::FOrdGreaterThan,
    Op::FUnordGreaterThan,
    Op::FOrdLessThanEqual,
    Op::FUnordLessThanEqual,
    Op::FOrdGreaterThanEqual,
    Op::FUnordGreaterThanEqual,
    Op::IsNan,
    Op::IsInf,
    Op::LogicalEqual,
    Op::LogicalNotEqual,
    Op::LogicalOr,
    Op::LogicalAnd,
    Op::LogicalNot,
    Op::Select,
    Op::CompositeConstruct,
    Op::CompositeExtract,
    Op::CompositeInsert,
    Op::VectorExtractDynamic,
    Op::VectorInsertDynamic,
    Op::VectorShuffle,
    Op::CopyObject,
    Op::Undef,
    Op::Phi,
    Op::BitFieldInsert,
    Op::BitFieldSExtract,
    Op::SDot,
    Op::UDot,
    Op::BitFieldUExtract,
    Op::BitReverse,
    Op::BitCount,
    Op::ExtInst,
];

/// `table[op]` is true for the opcodes of [`PURE_OPS`].
pub(crate) fn pure_table() -> Vec<bool> {
    let mut pure = vec![
        false;
        PURE_OPS
            .iter()
            .map(|op| *op as usize + 1)
            .max()
            .unwrap_or(0)
    ];
    for op in PURE_OPS {
        pure[*op as usize] = true;
    }
    pure
}
