//! Pixel first-lane reads through scalar selections and bounded complements of WQM masks.
use super::*;

/// Assemble the same mask operations for both console wave widths.
fn lines(wave32: bool, body: &[&str]) -> Vec<String> {
    body.iter()
        .map(|line| {
            if wave32 {
                let (op, args) = line.split_once(' ').unwrap();
                format!(
                    "{} {}",
                    op.replace("_b64", "_b32"),
                    args.replace("exec", "exec_lo")
                        .replace("vcc", "vcc_lo")
                        .replace("s[2:3]", "s2")
                        .replace("s[10:11]", "s10")
                )
            } else {
                format!("[w64] {line}")
            }
        })
        .collect()
}

fn pixel(wave32: bool, body: &[&str]) -> ParsedShader {
    let lines = lines(wave32, body);
    let refs: Vec<_> = lines.iter().map(String::as_str).collect();
    let mut p = ps_blob(0x100, &refs);
    p.native.ps.as_mut().unwrap().flags = if wave32 { 0x20 } else { 0 };
    p
}

/// Host subgroup sizes a first-lane read of each console width may run on: a wave32
/// program is refused on subgroups of 64 before any WQM proof.
fn subgroups(wave32: bool) -> &'static [u32] {
    if wave32 {
        &[32]
    } else {
        &[32, 64]
    }
}

fn accepted(wave32: bool, body: &[&str], helpers: bool) {
    let p = pixel(wave32, body);
    for &subgroup in subgroups(wave32) {
        let w = io::translate_stage(&p, &[], None, subgroup).unwrap().words;
        validate(&w);
        assert_eq!(count(&w, BUILT_IN, &[23]), usize::from(!helpers));
        assert!(insts(&w).iter().any(|(op, _)| matches!(*op, 338 | 339)));
    }
}

#[test]
fn pixel_wqm_scalar_selections_preserve_a_common_helper_policy() {
    for wave32 in [true, false] {
        for select in [
            "s_cselect_b64 s[10:11], exec, 0",
            "s_cselect_b64 s[10:11], 0, exec",
            "s_cselect_b64 s[10:11], vcc, exec",
        ] {
            for wqm in [true, false] {
                let mut body = Vec::new();
                if wqm {
                    body.push("s_wqm_b64 exec, exec");
                }
                body.extend([
                    "v_cmp_lt_u32 vcc, 3, v0",
                    "s_cmp_eq_u32 s8, 0",
                    select,
                    "s_mov_b64 exec, s[10:11]",
                    "v_readfirstlane_b32 s5, v0",
                ]);
                // The global WQM flag must not erase the Exact proof before this write.
                if !wqm {
                    body.push("s_wqm_b64 exec, exec");
                }
                accepted(wave32, &body, wqm);
            }
        }
    }
}

#[test]
fn pixel_wqm_complements_are_proved_only_inside_a_wqm_intersection() {
    for wave32 in [true, false] {
        for negate in ["s_not_b64 s[2:3], vcc", "s_xor_b64 s[2:3], vcc, -1"] {
            for intersect in [
                "s_and_b64 exec, exec, s[2:3]",
                "s_and_saveexec_b64 s[10:11], s[2:3]",
            ] {
                accepted(
                    wave32,
                    &[
                        "s_wqm_b64 exec, exec",
                        "v_cmp_lt_u32 vcc, 3, v0",
                        negate,
                        intersect,
                        "v_readfirstlane_b32 s5, v0",
                    ],
                    true,
                );
            }
        }
        // Selection, union, complement and narrowing, then a copy of the narrowed EXEC.
        accepted(
            wave32,
            &[
                "s_wqm_b64 exec, exec",
                "v_cmp_lt_u32 vcc, 3, v0",
                "s_cmp_eq_u32 s8, 0",
                "s_cselect_b64 s[10:11], exec, 0",
                "s_or_b64 s[10:11], s[10:11], vcc",
                "s_xor_b64 s[2:3], s[10:11], -1",
                "s_and_saveexec_b64 s[10:11], s[2:3]",
                "s_mov_b64 s[2:3], exec",
                "s_mov_b64 exec, s[2:3]",
                "v_readfirstlane_b32 s5, v0",
            ],
            true,
        );
    }
}

#[test]
fn pixel_wqm_mixed_selections_and_unbounded_complements_still_refuse() {
    let cases: &[&[&str]] = &[
        &[
            "s_wqm_b64 exec, exec",
            "s_not_b64 exec, exec",
            "v_readfirstlane_b32 s5, v0",
        ],
        &[
            "s_wqm_b64 exec, exec",
            "s_cmp_eq_u32 s8, 0",
            "s_cselect_b64 s[10:11], exec, -1",
            "s_mov_b64 exec, s[10:11]",
            "v_readfirstlane_b32 s5, v0",
        ],
        &[
            "s_mov_b64 s[2:3], exec",
            "s_wqm_b64 exec, exec",
            "s_cmp_eq_u32 s8, 0",
            "s_cselect_b64 s[10:11], s[2:3], exec",
            "s_mov_b64 exec, s[10:11]",
            "v_readfirstlane_b32 s5, v0",
        ],
        &[
            "v_cmp_lt_u32 vcc, 3, v0",
            "s_wqm_b64 exec, exec",
            "s_not_b64 s[2:3], vcc",
            "s_and_b64 exec, exec, s[2:3]",
            "v_readfirstlane_b32 s5, v0",
        ],
    ];
    for wave32 in [true, false] {
        for body in cases {
            let p = pixel(wave32, body);
            for &subgroup in subgroups(wave32) {
                match io::translate_stage(&p, &[], None, subgroup) {
                    Err(io::StageError::Spirv(SpirvError::Unsupported(u))) => {
                        assert_eq!(u.chunk, 7);
                        assert!(u.op.contains("unproved WQM state"), "{}", u.op);
                    }
                    r => panic!("{:?}", r.map(|t| t.words.len())),
                }
            }
        }
    }
}

#[test]
fn pixel_wqm_partial_uniformity_keeps_a_collective_for_an_escaping_scalar() {
    use crate::shader::{ir, structure};
    let body = [
        "s_wqm_b64 exec, exec",
        "s_mov_b64 s[2:3], exec",
        "s_cmp_eq_u32 s8, 0",
        "s_cselect_b64 s[10:11], exec, 0",
        "s_mov_b64 exec, s[10:11]",
        "v_mov_b32 v9, s8",
        "v_readfirstlane_b32 s5, v9",
        "s_mov_b64 exec, s[2:3]",
        "s_cmp_eq_u32 s5, 0",
        "s_cbranch_scc0 1",
        "v_mov_b32 v3, s5",
    ];
    for wave32 in [true, false] {
        let p = pixel(wave32, &body);
        let r = p.record().unwrap();
        let f = ir::build(
            p.native.code(r),
            gfx10::ENTRY,
            r.wave32(),
            &ir::EntryRegs::from_stage(r),
        )
        .unwrap();
        let m = structure::type_masks(&f);
        let read = f
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.instr.name() == "v_readfirstlane_b32")
            .unwrap();
        let Src::Val(source) = read.srcs[0][0] else {
            panic!("expected a VGPR")
        };
        assert!(matches!(
            m.uniform_vals[source.0 as usize],
            Some(structure::Dom::Exec(_))
        ));
        assert!(matches!(
            m.lanes.get(&read.instr.at),
            Some(structure::LaneUse::FirstLane)
        ));
        accepted(wave32, &body, true);
    }
}
