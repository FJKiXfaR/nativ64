//! Instruction lengths for x86-64, and what a copied instruction needs to keep working
//! somewhere else.
//!
//! The hook engine copies the instructions of a function's prologue into a trampoline and
//! jumps back. Only the length and the position of a relative field matter here: the decoder
//! never looks at what an instruction computes, and an encoding it does not know is an error
//! rather than a guess, because a wrong length would overwrite the middle of an instruction.

/// Where an instruction keeps the field that has to change when it moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reloc {
    /// No field depends on the address.
    None,
    /// `jmp`/`call`/`jcc`/`loop` with an 8-bit displacement at `at` from the instruction.
    Rel8 { at: u8 },
    /// The same with a 32-bit displacement.
    Rel32 { at: u8 },
    /// A `[rip + disp32]` operand: the displacement is at `at`.
    Rip32 { at: u8 },
}

/// One decoded instruction: how long it is and what moves with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub len: u8,
    pub reloc: Reloc,
}

/// Why a byte sequence could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The stream ended inside the instruction.
    Truncated,
    /// An encoding this decoder does not describe (an invalid opcode, or one that needs more
    /// of the manual than a length).
    Unknown { at: usize, opcode: u8 },
    /// Longer than the architectural 15-byte limit.
    TooLong,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated => write!(f, "the instruction runs past the end of the bytes"),
            Self::Unknown { at, opcode } => {
                write!(f, "no length for the opcode {opcode:#04x} at byte {at}")
            }
            Self::TooLong => write!(f, "longer than fifteen bytes"),
        }
    }
}

/// What follows the opcode.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Imm {
    None,
    I8,
    I16,
    /// `imm32`, or `imm16` under a 0x66 prefix.
    Z,
    /// `imm64` under REX.W, else `imm32` (the `mov r64, imm` form).
    V,
    /// `imm16` then `imm8` (`enter`).
    I16I8,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A ModRM byte, and the immediate kind after it.
    ModRm(Imm),
    /// ModRM only when the ModRM `reg` field is 0 or 1 (`test`/`not`/`neg`/`mul`...).
    ModRmGroup(Imm),
    NoModRm(Imm),
    /// A 64-bit offset operand (`mov al, [moffs]`), 32 bits under an address-size prefix.
    Moffs,
    Rel8,
    Rel32,
}

const fn m(imm: Imm) -> Shape {
    Shape::ModRm(imm)
}
const fn n(imm: Imm) -> Shape {
    Shape::NoModRm(imm)
}

/// The one-byte opcode map. `0x0f` (escape), `0x62` (EVEX), `0xc4`/`0xc5` (VEX), the prefixes
/// and REX are handled before the table is read, so their rows are unused.
static ONE: [Shape; 256] = {
    use Imm::*;
    let mut t = [n(None); 256];
    // 00-3f: the arithmetic group; 0x0f is the escape and the odd rows are invalid in 64-bit.
    let mut op = 0usize;
    while op < 0x40 {
        t[op] = m(None);
        op += 1;
    }
    t[0x06] = n(None);
    t[0x07] = n(None);
    t[0x0e] = n(None);
    t[0x16] = n(None);
    t[0x17] = n(None);
    t[0x1e] = n(None);
    t[0x1f] = n(None);
    t[0x27] = n(None);
    t[0x2f] = n(None);
    t[0x37] = n(None);
    t[0x3f] = n(None);
    // 40-4f: REX; 50-5f: push/pop; 60-61: invalid; 63: movsxd.
    op = 0x50;
    while op < 0x60 {
        t[op] = n(None);
        op += 1;
    }
    t[0x60] = n(None);
    t[0x61] = n(None);
    t[0x63] = m(None);
    t[0x68] = n(Z);
    t[0x69] = m(Z);
    t[0x6a] = n(I8);
    t[0x6b] = m(I8);
    op = 0x6c;
    while op < 0x70 {
        t[op] = n(None);
        op += 1;
    }
    op = 0x70;
    while op < 0x80 {
        t[op] = Shape::Rel8;
        op += 1;
    }
    t[0x80] = m(I8);
    t[0x81] = m(Z);
    t[0x82] = n(None);
    t[0x83] = m(I8);
    op = 0x84;
    while op < 0x90 {
        t[op] = m(None);
        op += 1;
    }
    op = 0x90;
    while op < 0xa0 {
        t[op] = n(None);
        op += 1;
    }
    op = 0xa0;
    while op < 0xa4 {
        t[op] = Shape::Moffs;
        op += 1;
    }
    op = 0xa4;
    while op < 0xa8 {
        t[op] = n(None);
        op += 1;
    }
    t[0xa8] = n(I8);
    t[0xa9] = n(Z);
    op = 0xaa;
    while op < 0xb0 {
        t[op] = n(None);
        op += 1;
    }
    op = 0xb0;
    while op < 0xb8 {
        t[op] = n(I8);
        op += 1;
    }
    op = 0xb8;
    while op < 0xc0 {
        t[op] = n(V);
        op += 1;
    }
    t[0xc0] = m(I8);
    t[0xc1] = m(I8);
    t[0xc2] = n(I16);
    t[0xc3] = n(None);
    t[0xc6] = m(I8);
    t[0xc7] = m(Z);
    t[0xc8] = n(I16I8);
    t[0xc9] = n(None);
    t[0xca] = n(I16);
    t[0xcb] = n(None);
    t[0xcc] = n(None);
    t[0xcd] = n(I8);
    t[0xce] = n(None);
    t[0xcf] = n(None);
    op = 0xd0;
    while op < 0xd4 {
        t[op] = m(None);
        op += 1;
    }
    t[0xd4] = n(None);
    t[0xd5] = n(None);
    t[0xd6] = n(None);
    t[0xd7] = n(None);
    op = 0xd8;
    while op < 0xe0 {
        t[op] = m(None);
        op += 1;
    }
    op = 0xe0;
    while op < 0xe4 {
        t[op] = Shape::Rel8;
        op += 1;
    }
    t[0xe4] = n(I8);
    t[0xe5] = n(I8);
    t[0xe6] = n(I8);
    t[0xe7] = n(I8);
    t[0xe8] = Shape::Rel32;
    t[0xe9] = Shape::Rel32;
    t[0xea] = n(None);
    t[0xeb] = Shape::Rel8;
    op = 0xec;
    while op < 0xf0 {
        t[op] = n(None);
        op += 1;
    }
    t[0xf1] = n(None);
    t[0xf4] = n(None);
    t[0xf5] = n(None);
    t[0xf6] = Shape::ModRmGroup(I8);
    t[0xf7] = Shape::ModRmGroup(Z);
    op = 0xf8;
    while op < 0xfe {
        t[op] = n(None);
        op += 1;
    }
    t[0xfe] = m(None);
    t[0xff] = m(None);
    t
};

/// The two-byte map (after `0x0f`). Everything not listed takes a ModRM and no immediate.
static TWO: [Shape; 256] = {
    use Imm::*;
    let mut t = [m(None); 256];
    // no ModRM
    let plain = [
        0x05usize, 0x06, 0x07, 0x08, 0x09, 0x0b, 0x0e, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x37,
        0x77, 0xa0, 0xa1, 0xa2, 0xa8, 0xa9, 0xaa, 0xc8, 0xc9, 0xca, 0xcb, 0xcc, 0xcd, 0xce, 0xcf,
    ];
    let mut k = 0usize;
    while k < plain.len() {
        t[plain[k]] = n(None);
        k += 1;
    }
    // `jcc rel32`
    let mut op = 0x80usize;
    while op < 0x90 {
        t[op] = Shape::Rel32;
        op += 1;
    }
    // ModRM then imm8
    let imm8 = [
        0x0f, 0x70, 0x71, 0x72, 0x73, 0xa4, 0xa5, 0xac, 0xba, 0xc2, 0xc4, 0xc5, 0xc6,
    ];
    let mut k = 0usize;
    while k < imm8.len() {
        t[imm8[k]] = m(I8);
        k += 1;
    }
    // three-byte escapes: `0f 38` never takes an immediate, `0f 3a` always takes one
    t[0x38] = m(None);
    t[0x3a] = m(I8);
    t
};

/// The prefixes that do not change the length of the rest (segment, lock, repeat) and the two
/// that do (0x66 operand size, 0x67 address size).
fn is_prefix(b: u8) -> bool {
    matches!(
        b,
        0xf0 | 0xf2 | 0xf3 | 0x2e | 0x36 | 0x3e | 0x26 | 0x64 | 0x65 | 0x66 | 0x67
    )
}

/// Decodes one instruction at the start of `code`.
pub fn decode(code: &[u8]) -> Result<Insn, DecodeError> {
    let mut at = 0usize;
    let mut opsize = false;
    let mut addrsize = false;
    let mut rex_w = false;
    loop {
        if at >= code.len() {
            return Err(DecodeError::Truncated);
        }
        let b = code[at];
        if at >= 15 {
            return Err(DecodeError::TooLong);
        }
        if is_prefix(b) {
            opsize |= b == 0x66;
            addrsize |= b == 0x67;
            at += 1;
            continue;
        }
        break;
    }
    if at >= code.len() {
        return Err(DecodeError::Truncated);
    }
    let byte = |i: usize| -> Result<u8, DecodeError> {
        code.get(i).copied().ok_or(DecodeError::Truncated)
    };
    let mut op = byte(at)?;
    if (0x40..=0x4f).contains(&op) {
        rex_w = op & 8 != 0;
        at += 1;
        op = byte(at)?;
    }
    // VEX and EVEX carry a ModRM in every encoding this decoder is asked about.
    if op == 0xc5 || op == 0xc4 {
        let vex_at = at;
        at += if op == 0xc5 { 2 } else { 3 };
        let map = if op == 0xc5 {
            1
        } else {
            byte(vex_at + 1)? & 0x1f
        };
        let opcode = byte(at)?;
        at += 1;
        let shape = match map {
            1 => ONE[opcode as usize],
            2 => TWO[opcode as usize],
            3 => Shape::ModRm(Imm::None),
            _ => {
                return Err(DecodeError::Unknown {
                    at: vex_at,
                    opcode: map,
                })
            }
        };
        return tail(code, &mut at, Shape::ModRm(match shape {
            Shape::ModRm(imm) | Shape::NoModRm(imm) | Shape::ModRmGroup(imm) => imm,
            _ => Imm::None,
        }), opsize, addrsize, rex_w);
    }
    if op == 0x62 {
        // EVEX: P0 P1 P2 then the opcode. A disp8 stays one byte whatever its scale.
        at += 3;
        let _opcode = byte(at)?;
        at += 1;
        let map = byte(at.saturating_sub(3))? & 0x03;
        let imm = match map {
            2 => Imm::None,
            3 => Imm::I8,
            _ => Imm::None,
        };
        return tail(
            code,
            &mut at,
            Shape::ModRm(imm),
            opsize,
            addrsize,
            rex_w,
        );
    }
    if op == 0x0f {
        at += 1;
        let second = byte(at)?;
        at += 1;
        if second == 0x38 || second == 0x3a {
            let third = byte(at)?;
            let _ = third;
            at += 1;
            let imm = if second == 0x3a { Imm::I8 } else { Imm::None };
            return tail(code, &mut at, Shape::ModRm(imm), opsize, addrsize, rex_w);
        }
        return tail(
            code,
            &mut at,
            TWO[second as usize],
            opsize,
            addrsize,
            rex_w,
        );
    }
    let shape = ONE[op as usize];
    // The invalid rows of the one-byte map (the 32-bit-only opcodes) are not instructions.
    if matches!(shape, Shape::NoModRm(Imm::None)) && is_invalid(op) {
        return Err(DecodeError::Unknown { at, opcode: op });
    }
    // past the opcode: the shapes describe what follows it
    at += 1;
    tail(code, &mut at, shape, opsize, addrsize, rex_w)
}

fn is_invalid(op: u8) -> bool {
    matches!(
        op,
        0x06 | 0x07 | 0x0e | 0x16 | 0x17 | 0x1e | 0x1f | 0x27 | 0x2f | 0x37 | 0x3f | 0x60 | 0x61
            | 0x82 | 0xea | 0xce | 0xcf | 0xd4 | 0xd5
    )
}

/// Consumes the ModRM byte, the displacement and the immediate, and returns the instruction.
fn tail(
    code: &[u8],
    at: &mut usize,
    shape: Shape,
    opsize: bool,
    addrsize: bool,
    rex_w: bool,
) -> Result<Insn, DecodeError> {
    let byte = |i: usize| -> Result<u8, DecodeError> {
        code.get(i).copied().ok_or(DecodeError::Truncated)
    };
    let mut reloc = Reloc::None;
    let mut imm = Imm::None;
    match shape {
        Shape::Rel8 => {
            *at += 1;
            reloc = Reloc::Rel8 {
                at: (*at - 1) as u8,
            };
        }
        Shape::Rel32 => {
            *at += 4;
            reloc = Reloc::Rel32 {
                at: (*at - 4) as u8,
            };
        }
        Shape::Moffs => {
            // the address size decides: eight bytes, or four under 0x67
            *at += if addrsize { 4 } else { 8 };
        }
        Shape::NoModRm(i) => imm = i,
        Shape::ModRm(i) => {
            imm = i;
            let modrm = byte(*at)?;
            *at += 1;
            let md = modrm >> 6;
            let rm = modrm & 7;
            if md != 3 {
                let mut disp = 0usize;
                match md {
                    0 if rm == 5 => {
                        // [rip + disp32]
                        disp = 4;
                        reloc = Reloc::Rip32 { at: *at as u8 };
                    }
                    1 => disp = 1,
                    2 => disp = 4,
                    _ => {}
                }
                // SIB: the base field decides whether a displacement follows
                if rm == 4 {
                    let sib = byte(*at)?;
                    if md == 0 && sib & 7 == 5 {
                        disp = 4;
                        reloc = Reloc::None;
                    }
                    *at += 1;
                }
                *at += disp;
            }
        }
        Shape::ModRmGroup(i) => {
            let modrm = byte(*at)?;
            *at += 1;
            let md = modrm >> 6;
            let rm = modrm & 7;
            if md != 3 {
                let mut disp = 0usize;
                match md {
                    0 if rm == 5 => {
                        disp = 4;
                        reloc = Reloc::Rip32 { at: *at as u8 };
                    }
                    1 => disp = 1,
                    2 => disp = 4,
                    _ => {}
                }
                if rm == 4 {
                    let sib = byte(*at)?;
                    if md == 0 && sib & 7 == 5 {
                        disp = 4;
                        reloc = Reloc::None;
                    }
                    *at += 1;
                }
                *at += disp;
            }
            if modrm >> 3 & 7 < 2 {
                imm = i;
            }
        }
    }
    let imm_len = match imm {
        Imm::None => 0,
        Imm::I8 => 1,
        Imm::I16 => 2,
        Imm::Z => {
            if opsize {
                2
            } else {
                4
            }
        }
        Imm::V => {
            if rex_w {
                8
            } else {
                4
            }
        }
        Imm::I16I8 => 3,
    };
    *at += imm_len;
    if *at > 15 {
        return Err(DecodeError::TooLong);
    }
    if *at > code.len() {
        return Err(DecodeError::Truncated);
    }
    Ok(Insn {
        len: *at as u8,
        reloc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn len(bytes: &[u8]) -> u8 {
        decode(bytes).expect("decodes").len
    }

    #[test]
    fn common_prologue_instructions_have_their_lengths() {
        // push rbp
        assert_eq!(len(&[0x55]), 1);
        // mov rbp, rsp
        assert_eq!(len(&[0x48, 0x89, 0xe5]), 3);
        // sub rsp, 0x28
        assert_eq!(len(&[0x48, 0x83, 0xec, 0x28]), 4);
        // mov [rsp+0x30], rcx
        assert_eq!(len(&[0x48, 0x89, 0x4c, 0x24, 0x30]), 5);
        // mov rax, [rip+0x1234]
        assert_eq!(len(&[0x48, 0x8b, 0x05, 0x34, 0x12, 0x00, 0x00]), 7);
        // call rel32
        assert_eq!(len(&[0xe8, 0, 0, 0, 0]), 5);
        // jmp rel8
        assert_eq!(len(&[0xeb, 0x10]), 2);
        // nop dword [rax+rax*1+0] (0f 1f 44 00 00)
        assert_eq!(len(&[0x0f, 0x1f, 0x44, 0x00, 0x00]), 5);
        // mov rax, imm64
        assert_eq!(
            len(&[0x48, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8]),
            10
        );
        // vmovaps ymm0, [rsp] (C5 FC 28 04 24)
        assert_eq!(len(&[0xc5, 0xfc, 0x28, 0x04, 0x24]), 5);
        // mov [rip+0], eax with an address-size prefix
        assert_eq!(len(&[0x67, 0x89, 0x05, 0, 0, 0, 0]), 7);
        // test eax, imm32 (f7 c0 ...)
        assert_eq!(len(&[0xf7, 0xc0, 1, 0, 0, 0]), 6);
        // neg eax (f7 d8): group 3, no immediate
        assert_eq!(len(&[0xf7, 0xd8]), 2);
    }

    #[test]
    fn relocate_fields_are_located() {
        let i = decode(&[0xe8, 1, 2, 3, 4]).unwrap();
        assert_eq!(i.reloc, Reloc::Rel32 { at: 1 });
        let i = decode(&[0x75, 0x10]).unwrap();
        assert_eq!(i.reloc, Reloc::Rel8 { at: 1 });
        let i = decode(&[0x48, 0x8b, 0x05, 1, 2, 3, 4]).unwrap();
        assert_eq!(i.reloc, Reloc::Rip32 { at: 3 });
        // [rsp+8] is not relative to the instruction
        let i = decode(&[0x48, 0x8b, 0x44, 0x24, 0x08]).unwrap();
        assert_eq!(i.reloc, Reloc::None);
    }

    #[test]
    fn an_unknown_encoding_is_an_error_not_a_guess() {
        for bytes in [
            // the 32-bit-only rows of the map
            &[0x06u8][..],
            &[0x60][..],
            &[0xce][..],
            &[0xd4, 0x0a][..],
            // a prefix with nothing after it
            &[0x66][..],
        ] {
            assert!(decode(bytes).is_err(), "{bytes:02x?}");
        }
    }
}
