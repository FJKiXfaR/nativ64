//! Text listing of a decoded program, close to the assembler syntax of the D3D tools.

use super::decode::{opcode_name, ty, Index, Inst, Modifier, Operand, Program, Select};
use std::fmt::Write;

const COMP: [char; 4] = ['x', 'y', 'z', 'w'];

fn imm_word(w: u32) -> String {
    let f = f32::from_bits(w);
    if w == 0 {
        "0".into()
    } else if f.is_finite() && f.abs() >= 1e-6 && f.abs() < 1e9 {
        format!("{f:?}")
    } else {
        format!("0x{w:x}")
    }
}

fn index(i: &Index) -> String {
    match i {
        Index::Imm(v) => v.to_string(),
        Index::Rel(r) => operand(r),
        Index::ImmRel(v, r) => format!("{} + {v}", operand(r)),
    }
}

/// One operand in assembler syntax.
pub fn operand(o: &Operand) -> String {
    let mut s = String::new();
    if matches!(o.modifier, Modifier::Neg | Modifier::AbsNeg) {
        s.push('-');
    }
    if matches!(o.modifier, Modifier::Abs | Modifier::AbsNeg) {
        s.push('|');
    }
    if o.ty == ty::IMMEDIATE32 || o.ty == ty::IMMEDIATE64 {
        let v: Vec<String> = o.imm.iter().map(|&w| imm_word(w)).collect();
        let _ = write!(s, "l({})", v.join(", "));
    } else {
        s.push_str(o.type_name());
        match o.indices.len() {
            0 => {}
            1 if matches!(
                o.ty,
                ty::TEMP | 1 | 2 | ty::SAMPLER | ty::RESOURCE | ty::UAV
            ) =>
            {
                let _ = write!(s, "{}", index(&o.indices[0]));
            }
            _ if o.ty == ty::CONSTANT_BUFFER && o.indices.len() == 2 => {
                let _ = write!(s, "{}[{}]", index(&o.indices[0]), index(&o.indices[1]));
            }
            _ => {
                for i in &o.indices {
                    let _ = write!(s, "[{}]", index(i));
                }
            }
        }
        match o.select {
            Select::Mask(m) if m != 0 => {
                s.push('.');
                for (i, c) in COMP.iter().enumerate() {
                    if m >> i & 1 != 0 {
                        s.push(*c);
                    }
                }
            }
            Select::Swizzle(w) => {
                s.push('.');
                for c in w {
                    s.push(COMP[c as usize]);
                }
            }
            Select::Scalar(c) => {
                s.push('.');
                s.push(COMP[c as usize]);
            }
            _ => {}
        }
    }
    if matches!(o.modifier, Modifier::Abs | Modifier::AbsNeg) {
        s.push('|');
    }
    s
}

/// One instruction on one line.
pub fn inst(i: &Inst) -> String {
    let mut s = match opcode_name(i.opcode) {
        Some(n) => n.to_string(),
        None => format!("op{}", i.opcode),
    };
    if i.saturate() && !s.starts_with("dcl") {
        s.push_str("_sat");
    }
    if !i.valid {
        let _ = write!(s, " ; undecoded {:x?}", i.imm);
        return s;
    }
    let mut parts: Vec<String> = i.operands.iter().map(operand).collect();
    if i.opcode == super::decode::OP_CUSTOMDATA {
        parts.push(format!("class {} ({} words)", i.control, i.imm.len()));
    } else {
        // the tessellator declarations carry their value in the control bits
        match i.opcode {
            147 | 148 => parts.push(format!("{}", i.control & 0x3f)),
            149..=151 => parts.push(format!("{}", i.control & 7)),
            _ => {}
        }
        parts.extend(i.imm.iter().map(|w| format!("{w}")));
    }
    if !parts.is_empty() {
        s.push(' ');
        s.push_str(&parts.join(", "));
    }
    s
}

pub fn program(p: &Program) -> String {
    let mut s = format!("{}_{}_{}\n", p.kind.name(), p.major, p.minor);
    for i in &p.insts {
        s.push_str(&inst(i));
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::super::decode::{build::*, decode};

    #[test]
    fn lists_a_small_program() {
        let imm = vec![2 | 0xf << 4 | 4 << 12, 0x3f800000, 0, 0x40000000, 7];
        let p = decode(&shex(
            1,
            5,
            &[
                op(104, 0, &[], &[2]),
                op(
                    50,
                    1 << 2,
                    &[
                        &mask(0, 0b0111, &[0]),
                        &swz(1, [0, 1, 2, 2], &[0]),
                        &swz(8, [3; 4], &[0, 1]),
                        &imm,
                    ],
                    &[],
                ),
                op(62, 0, &[], &[]),
            ],
        ))
        .unwrap();
        let t = super::program(&p);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], "vs_5_0");
        assert_eq!(lines[1], "dcl_temps 2");
        assert_eq!(
            lines[2],
            "mad_sat r0.xyz, v0.xyzz, cb0[1].wwww, l(1.0, 0, 2.0, 0x7)"
        );
        assert_eq!(lines[3], "ret");
    }
}
