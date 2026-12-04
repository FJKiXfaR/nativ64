use super::*;
use crate::shader::spirv::Host;

fn program(body: &[String], wide: bool, bytes: u32) -> ParsedShader {
    let mut lines: Vec<String> = CS_BUFFER.iter().map(|s| s.to_string()).collect();
    if wide {
        // Force the common u64 allocation without modifying the tested region.
        lines.extend([
            "v_mov_b32 v10, 0".into(),
            "v_mov_b32 v11, 0".into(),
            "v_mov_b32 v12, 0".into(),
            "ds_add_u64 v10, v[11:12]".into(),
            "s_barrier".into(),
        ]);
    }
    lines.extend_from_slice(body);
    let mut c = CsSpec::new(4 << 1, [64, 1, 1]);
    c.lds = bytes;
    cs_blob(&lines.iter().map(String::as_str).collect::<Vec<_>>(), &c)
}

fn output(p: &ParsedShader, wide: bool) -> Option<Vec<u32>> {
    let t = translate_full(p, None);
    // Byte/half support must never require 64-bit atomics on ordinary LDS.
    if !wide {
        let host = Host {
            shared_int64: false,
            ..Default::default()
        };
        validate(
            &io::translate_stage_on(p, &[], None, 64, host)
                .unwrap()
                .words,
        );
    }
    let g = device()?;
    if wide && !g.shared_int64 {
        return None;
    }
    let _lock = super::super::GPU_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    Some(
        g.run_stage(&t.words, [1, 1, 1], &[], &[], &[], 64)
            .unwrap()
            .0,
    )
}

fn read_form(name: &str, bits: u32, signed: bool, d16: bool, hi: bool) {
    for wide in [false, true] {
        for byte in 0..4 {
            let lines = [
                "v_lshlrev_b32 v1, 3, v0".into(),
                "v_mov_b32 v2, 0x80ff7f01".into(),
                "v_mov_b32 v3, 0x80ff7f01".into(),
                "ds_write_b64 v1, v[2:3] offset:260".into(),
                "s_barrier".into(),
                "v_mov_b32 v6, 0xa55ac33c".into(),
                "v_and_b32 v7, 1, v0".into(),
                "v_cmp_eq_u32 vcc, 0, v7".into(),
                "s_and_saveexec_b64 s[10:11], vcc".into(),
                format!("{name} v6, v1 offset:{}", 260 + byte),
                "s_mov_b64 exec, -1".into(),
                "v_lshlrev_b32 v4, 2, v0".into(),
                "buffer_store_dword v6, v4, s[12:15], 0 offen".into(),
            ];
            let p = program(&lines, wide, 772);
            let t = translate_full(&p, None);
            assert_eq!(count_op(&t.words, 230), if wide { 2 } else { 0 });
            let Some(out) = output(&p, wide) else {
                continue;
            };
            // Explicit byte stream includes a short crossing a dword boundary.
            let bytes = [1u32, 0x7f, 0xff, 0x80, 1];
            let mut value = bytes[byte as usize];
            if bits == 16 {
                value |= bytes[byte as usize + 1] << 8;
            }
            if signed {
                value = if bits == 8 {
                    value as u8 as i8 as i32 as u32
                } else {
                    value as u16 as i16 as i32 as u32
                };
            }
            if d16 {
                value = if hi {
                    (value & 0xffff) << 16 | 0xc33c
                } else {
                    0xa55a0000 | (value & 0xffff)
                };
            }
            for (lane, &got) in out.iter().enumerate() {
                assert_eq!(
                    got,
                    if lane % 2 == 0 { value } else { 0xa55ac33c },
                    "{name}, byte {byte}, wide {wide}, lane {lane}"
                );
            }
        }
    }
}

fn write_form(name: &str, bits: u32, hi: bool) {
    for wide in [false, true] {
        for masked in [false, true] {
            for bias in 0..(if bits == 16 { 2 } else { 1 }) {
                let mut lines = vec![
                    "v_lshlrev_b32 v1, 2, v0".into(),
                    "v_mov_b32 v2, 0x44332211".into(),
                    "ds_write_b32 v1, v2 offset:260".into(),
                    "s_barrier".into(),
                    format!(
                        "v_add_nc_u32 v2, {}, v0",
                        if bits == 8 { 0x80 } else { 0x8000 }
                    ),
                    format!("v_lshlrev_b32 v3, {}, v0", if bits == 8 { 0 } else { 1 }),
                ];
                if hi {
                    lines.extend([
                        "v_lshlrev_b32 v2, 16, v2".into(),
                        "v_or_b32 v2, 0x55aa, v2".into(),
                    ]);
                }
                if masked {
                    lines.extend([
                        "v_and_b32 v7, 1, v0".into(),
                        "v_cmp_eq_u32 vcc, 0, v7".into(),
                        "s_and_saveexec_b64 s[10:11], vcc".into(),
                    ]);
                }
                lines.extend([
                    format!("{name} v3, v2 offset:{}", 260 + bias),
                    "s_mov_b64 exec, -1".into(),
                    "s_barrier".into(),
                    "ds_read_b32 v6, v1 offset:260".into(),
                    "buffer_store_dword v6, v1, s[12:15], 0 offen".into(),
                ]);
                let p = program(&lines, wide, 516);
                let t = translate_full(&p, None);
                assert!(count_op(&t.words, 230) > 0, "stores need a retrying CAS");
                let Some(out) = output(&p, wide) else {
                    continue;
                };
                let mut bytes = [0x11, 0x22, 0x33, 0x44].repeat(64);
                for lane in 0..64 {
                    if masked && lane % 2 != 0 {
                        continue;
                    }
                    let value = if bits == 8 {
                        0x80 + lane
                    } else {
                        0x8000 + lane
                    };
                    let at = bias as usize + lane * bits as usize / 8;
                    bytes[at] = value as u8;
                    if bits == 16 {
                        bytes[at + 1] = (value >> 8) as u8;
                    }
                }
                let expected: Vec<u32> = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| u32::from_le_bytes(*b))
                    .collect();
                assert_eq!(
                    out, expected,
                    "{name}, wide {wide}, masked {masked}, bias {bias}"
                );
            }
        }
    }
}

macro_rules! reads {
    ($($test:ident: $name:literal, $bits:literal, $signed:literal, $d16:literal, $hi:literal;)*) => { $(
        #[test]
        fn $test() { read_form($name, $bits, $signed, $d16, $hi); }
    )* };
}
reads! {
    read_u8: "ds_read_u8", 8, false, false, false;
    read_i8: "ds_read_i8", 8, true, false, false;
    read_u16: "ds_read_u16", 16, false, false, false;
    read_i16: "ds_read_i16", 16, true, false, false;
    read_u8_d16: "ds_read_u8_d16", 8, false, true, false;
    read_u8_d16_hi: "ds_read_u8_d16_hi", 8, false, true, true;
    read_i8_d16: "ds_read_i8_d16", 8, true, true, false;
    read_i8_d16_hi: "ds_read_i8_d16_hi", 8, true, true, true;
    read_u16_d16: "ds_read_u16_d16", 16, false, true, false;
    read_u16_d16_hi: "ds_read_u16_d16_hi", 16, false, true, true;
}

#[test]
fn write_b8() {
    write_form("ds_write_b8", 8, false);
}
#[test]
fn write_b16() {
    write_form("ds_write_b16", 16, false);
}
#[test]
fn write_b8_d16_hi() {
    write_form("ds_write_b8_d16_hi", 8, true);
}
#[test]
fn write_b16_d16_hi() {
    write_form("ds_write_b16_d16_hi", 16, true);
}

#[test]
fn subword_bounds_use_bytes_and_keep_the_other_destination_half() {
    for wide in [false, true] {
        for (name, expected) in [
            ("ds_read_u8", 0),
            ("ds_read_i8", 0),
            ("ds_read_u16", 0),
            ("ds_read_i16", 0),
            ("ds_read_u8_d16", 0xa55a0000),
            ("ds_read_i8_d16", 0xa55a0000),
            ("ds_read_u16_d16", 0xa55a0000),
            ("ds_read_u8_d16_hi", 0x0000c33c),
            ("ds_read_i8_d16_hi", 0x0000c33c),
            ("ds_read_u16_d16_hi", 0x0000c33c),
        ] {
            let addresses: &[u32] = if name.starts_with("ds_read_u16") || name == "ds_read_i16" {
                &[6, 0xffff_fffe]
            } else {
                &[7, 0xffff_ffff]
            };
            for &addr in addresses {
                let lines = [
                    format!("v_mov_b32 v1, {addr:#x}"),
                    "v_mov_b32 v6, 0xa55ac33c".into(),
                    format!("{name} v6, v1"),
                    "v_lshlrev_b32 v4, 2, v0".into(),
                    "buffer_store_dword v6, v4, s[12:15], 0 offen".into(),
                ];
                if let Some(out) = output(&program(&lines, wide, 7), wide) {
                    assert_eq!(out, vec![expected; 64], "{name}, addr {addr:#x}");
                }
            }
        }
        for (name, hi, size, expected) in [
            ("ds_write_b8", false, 1, 0x44cd2211),
            ("ds_write_b8_d16_hi", true, 1, 0x44cd2211),
            ("ds_write_b16", false, 2, 0x4433abcd),
            ("ds_write_b16_d16_hi", true, 2, 0x4433abcd),
        ] {
            let lines = [
                "v_lshlrev_b32 v4, 2, v0".into(),
                "v_mov_b32 v1, 0".into(),
                "v_mov_b32 v2, 0x44332211".into(),
                // Only lane zero initializes and writes the tiny allocation.
                "s_mov_b64 exec, 1".into(),
                "ds_write_b32 v1, v2 offset:4".into(),
                format!(
                    "v_mov_b32 v2, {}",
                    if hi { "0xabcd1234" } else { "0x1234abcd" }
                ),
                format!("{name} v1, v2 offset:{}", if size == 2 { 4 } else { 6 }),
                "v_mov_b32 v2, 0".into(),
                // A partially fitting short, or the first invalid byte, is dropped.
                format!("{name} v1, v2 offset:{}", 8 - size),
                "s_mov_b64 exec, -1".into(),
                "s_barrier".into(),
                "ds_read_b32 v6, v1 offset:4".into(),
                "buffer_store_dword v6, v4, s[12:15], 0 offen".into(),
            ];
            if let Some(out) = output(&program(&lines, wide, 7), wide) {
                assert_eq!(out, vec![expected; 64], "{name}, wide {wide}");
            }
        }
    }
}

#[test]
fn subword_forms_refuse_gds_and_absent_lds() {
    for (name, read) in [
        ("ds_write_b8", false),
        ("ds_write_b16", false),
        ("ds_write_b8_d16_hi", false),
        ("ds_write_b16_d16_hi", false),
        ("ds_read_u8", true),
        ("ds_read_i8", true),
        ("ds_read_u16", true),
        ("ds_read_i16", true),
        ("ds_read_u8_d16", true),
        ("ds_read_u8_d16_hi", true),
        ("ds_read_i8_d16", true),
        ("ds_read_i8_d16_hi", true),
        ("ds_read_u16_d16", true),
        ("ds_read_u16_d16_hi", true),
    ] {
        let line = if read {
            format!("{name} v6, v1")
        } else {
            format!("{name} v1, v2")
        };
        let mut lines = vec![
            "s_mov_b32 m0, -1".into(),
            "v_mov_b32 v1, 0".into(),
            "v_mov_b32 v2, 1".into(),
            "v_mov_b32 v6, 2".into(),
            line.clone(),
        ];
        assert!(
            refused_cs(&program(&lines, false, 0)).1.contains("no LDS"),
            "{name}"
        );
        *lines.last_mut().unwrap() = format!("{line} gds");
        assert!(
            refused_cs(&program(&lines, false, 512))
                .1
                .contains("on GDS"),
            "{name}"
        );
    }
}

#[test]
fn d16_preserved_lane_data_is_not_mistaken_for_a_uniform_load() {
    for (name, old, expected) in [
        ("ds_read_u8_d16", "v_lshlrev_b32 v6, 16, v0", 0x7f),
        ("ds_read_u8_d16_hi", "v_mov_b32 v6, v0", 0x007f0000),
    ] {
        let lines = [
            "v_lshlrev_b32 v4, 2, v0".into(),
            "v_mov_b32 v2, 0x7f".into(),
            "ds_write_b32 v4, v2".into(),
            "s_barrier".into(),
            old.into(),
            "v_mov_b32 v1, 0".into(),
            format!("{name} v6, v1"),
            "v_readfirstlane_b32 s5, v6".into(),
            "v_mov_b32 v6, s5".into(),
            "buffer_store_dword v6, v4, s[12:15], 0 offen".into(),
        ];
        let p = program(&lines, false, 256);
        // Everything runs on every host: translation with the console wave of 64
        // (`translate_full`), the no-64-bit-atomics host validation and spirv-val
        // (both inside `output`), and the 64-lane device execution. Only the
        // cross-half comparison is width-dependent: `run_stage` lets the driver pick
        // its default subgroup size (32 on NVIDIA), where the first-lane read is
        // subgroup-local, so past the first subgroup each lane reads its own
        // subgroup's first lane, not lane 0's. The first subgroup's lanes always
        // read lane 0's value, and on a host whose subgroup covers the wave (64 or
        // more) that is the whole 64-lane result.
        if let (Some(g), Some(out)) = (device(), output(&p, false)) {
            let s = (g.subgroups.size as usize).min(64);
            assert!(
                out[..s].iter().all(|&v| v == expected),
                "{name}: first subgroup of {s} lanes, got {out:?}"
            );
            if g.subgroups.size >= 64 {
                assert_eq!(out, vec![expected; 64], "{name}");
            }
        }
    }
}

// No console alignment mode has been established. These are translation-policy
// tests, not measurements of unaligned DS instructions on console hardware.
const SINGLE_FORMS: &[(&str, &str, u32)] = &[
    ("ds_read_u8", "v6, v1", 1),
    ("ds_read_i8", "v6, v1", 1),
    ("ds_read_u8_d16", "v6, v1", 1),
    ("ds_read_i8_d16", "v6, v1", 1),
    ("ds_read_u8_d16_hi", "v6, v1", 1),
    ("ds_read_i8_d16_hi", "v6, v1", 1),
    ("ds_write_b8", "v1, v2", 1),
    ("ds_write_b8_d16_hi", "v1, v2", 1),
    ("ds_read_u16", "v6, v1", 2),
    ("ds_read_i16", "v6, v1", 2),
    ("ds_read_u16_d16", "v6, v1", 2),
    ("ds_read_u16_d16_hi", "v6, v1", 2),
    ("ds_write_b16", "v1, v2", 2),
    ("ds_write_b16_d16_hi", "v1, v2", 2),
    ("ds_read_b32", "v6, v1", 4),
    ("ds_write_b32", "v1, v2", 4),
    ("ds_read_b64", "v[6:7], v1", 8),
    ("ds_write_b64", "v1, v[2:3]", 8),
    ("ds_read_b96", "v[6:8], v1", 16),
    ("ds_write_b96", "v1, v[2:4]", 16),
    ("ds_read_b128", "v[6:9], v1", 16),
    ("ds_write_b128", "v1, v[2:5]", 16),
];

fn alignment_program(addr: u32, op: String, wide: bool) -> ParsedShader {
    program(
        &[
            format!("v_mov_b32 v1, {addr:#x}"),
            "v_mov_b32 v2, 1".into(),
            "v_mov_b32 v3, 2".into(),
            "v_mov_b32 v4, 3".into(),
            "v_mov_b32 v5, 4".into(),
            "v_mov_b32 v6, 0xa55ac33c".into(),
            op,
        ],
        wide,
        1024,
    )
}

fn check_alignment(p: &ParsedShader, name: &str, byte: u32, alignment: u32) {
    if byte & (alignment - 1) == 0 {
        translate_full(p, None);
    } else {
        let (_, why) = refused_cs(p);
        assert!(why.contains(name), "{why}");
        assert!(
            why.contains(&format!("unaligned constant LDS address {byte:#x}")),
            "{why}"
        );
        assert!(
            why.contains("console SH_MEM_CONFIG alignment mode is unknown"),
            "{why}"
        );
    }
}

#[test]
fn constant_lds_alignment_checks_the_full_effective_byte_address() {
    for wide in [false, true] {
        for &(name, operands, alignment) in SINGLE_FORMS {
            // Low-bit residues, dword-aligned wider accesses, and wrapping sums.
            for addr in [0u32, 1, 2, 3, 4, 8, 15, 0xffff_fffd] {
                for offset in [0, 259, 260] {
                    let p =
                        alignment_program(addr, format!("{name} {operands} offset:{offset}"), wide);
                    check_alignment(&p, name, addr.wrapping_add(offset), alignment);
                }
            }
        }
    }
}

#[test]
fn constant_paired_lds_alignment_uses_scaled_offsets() {
    for wide in [false, true] {
        for (name, operands, alignment) in [
            ("ds_read2_b32", "v[6:7], v1", 4),
            ("ds_write2_b32", "v1, v2, v3", 4),
            ("ds_read2_b64", "v[6:9], v1", 8),
            ("ds_write2_b64", "v1, v[2:3], v[4:5]", 8),
            ("ds_read2st64_b32", "v[6:7], v1", 4),
            ("ds_write2st64_b32", "v1, v2, v3", 4),
            ("ds_read2st64_b64", "v[6:9], v1", 8),
            ("ds_write2st64_b64", "v1, v[2:3], v[4:5]", 8),
        ] {
            for addr in [0, 1, 2, 3, 4, 8] {
                let p =
                    alignment_program(addr, format!("{name} {operands} offset0:1 offset1:2"), wide);
                // Both scaled offsets are multiples of element alignment.
                let scale = alignment * if name.contains("st64") { 64 } else { 1 };
                check_alignment(&p, name, addr + scale, alignment);
            }
        }
    }
}

#[test]
fn constant_lds_alignment_follows_copies_under_partial_exec() {
    for name in ["ds_read_u16", "ds_read_b32"] {
        let p = program(
            &[
                "s_mov_b64 exec, 1".into(),
                "v_mov_b32 v1, 1".into(),
                "v_mov_b32 v3, v1".into(),
                format!("{name} v6, v3"),
            ],
            false,
            64,
        );
        let (_, why) = refused_cs(&p);
        assert!(why.contains("unaligned constant LDS address 0x1"), "{why}");
    }
}

#[test]
fn halfword_loads_at_two_mod_four_read_the_upper_half() {
    // These addresses are aligned for u16, but not b32. Check the first and
    // second dword of a qword, including the last two bytes of the allocation.
    for wide in [false, true] {
        for byte in [2, 6] {
            for dynamic in [false, true] {
                for (name, expected) in [
                    ("ds_read_u16", 0x80ff),
                    ("ds_read_i16", 0xffff80ff),
                    ("ds_read_u16_d16", 0xa55a80ff),
                    ("ds_read_u16_d16_hi", 0x80ffc33c),
                ] {
                    let mut lines = vec![
                        "v_mov_b32 v1, 0".into(),
                        "v_mov_b32 v2, 0x80ff2211".into(),
                        "v_mov_b32 v3, 0x80ff6655".into(),
                        "s_mov_b64 exec, 1".into(),
                        "ds_write_b64 v1, v[2:3]".into(),
                        "s_mov_b64 exec, -1".into(),
                        "s_barrier".into(),
                        "v_mov_b32 v6, 0xa55ac33c".into(),
                    ];
                    if dynamic {
                        // The address is not folded to a constant by the IR.
                        lines.extend([
                            "v_and_b32 v1, 0, v0".into(),
                            format!("v_add_nc_u32 v1, {byte}, v1"),
                        ]);
                    } else {
                        lines.push(format!("v_mov_b32 v1, {byte}"));
                    }
                    lines.extend([
                        format!("{name} v6, v1"),
                        "v_lshlrev_b32 v4, 2, v0".into(),
                        "buffer_store_dword v6, v4, s[12:15], 0 offen".into(),
                    ]);
                    if let Some(out) = output(&program(&lines, wide, 8), wide) {
                        assert_eq!(
                            out,
                            vec![expected; 64],
                            "{name}, byte {byte}, wide {wide}, dynamic {dynamic}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn halfword_stores_at_two_mod_four_preserve_the_lower_half() {
    for wide in [false, true] {
        for byte in [2, 6] {
            for (name, data) in [
                ("ds_write_b16", "0xdeadbeef"),
                ("ds_write_b16_d16_hi", "0xbeefdead"),
            ] {
                let lines = [
                    "v_mov_b32 v1, 0".into(),
                    "v_mov_b32 v2, 0x44332211".into(),
                    "v_mov_b32 v3, 0x88776655".into(),
                    "s_mov_b64 exec, 1".into(),
                    "ds_write_b64 v1, v[2:3]".into(),
                    format!("v_mov_b32 v2, {data}"),
                    format!("{name} v1, v2 offset:{byte}"),
                    "s_mov_b64 exec, -1".into(),
                    "s_barrier".into(),
                    format!("ds_read_b32 v6, v1 offset:{}", byte & !3),
                    "v_lshlrev_b32 v4, 2, v0".into(),
                    "buffer_store_dword v6, v4, s[12:15], 0 offen".into(),
                ];
                if let Some(out) = output(&program(&lines, wide, 8), wide) {
                    let expected = if byte == 2 { 0xbeef2211 } else { 0xbeef6655 };
                    assert_eq!(out, vec![expected; 64], "{name}, byte {byte}, wide {wide}");
                }
            }
        }
    }
}
