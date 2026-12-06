use super::*;

// Enumerate bit positions rather than using the prefix-mask construction under test.
fn expected(mask: u32, acc: u32, lane: u32, hi: bool) -> u32 {
    let base = if hi { 32 } else { 0 };
    let count = (0..32)
        .filter(|&bit| base + bit < lane && mask & (1 << bit) != 0)
        .count() as u32;
    acc.wrapping_add(count)
}

fn prepared(lines: &[&str], host: u32) -> (Func, Structured) {
    let (f, mut s) = wave_ok(lines);
    s.exchange = crate::shader::io::refuse_wave(&f, &s, host, false).unwrap();
    validate(&translate_wave(&f, &s, 128).unwrap().words);
    (f, s)
}

#[test]
fn mbcnt_numeric_words_are_local_on_both_host_widths() {
    let lines = [
        "[w64] v_mbcnt_lo_u32_b32 v1, s0, 7",
        "[w64] v_mbcnt_hi_u32_b32 v2, s1, v3",
        "[w64] v_mbcnt_lo_u32_b32 v4, v0, v3",
        "[w64] v_mbcnt_hi_u32_b32 v5, v0, v3",
        "[w64] v_mbcnt_lo_u32_b32 v6, 0, 5",
        "[w64] v_mbcnt_hi_u32_b32 v7, 1, 0",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        assert!(s.exchange.is_empty());
        for mask in [0, u32::MAX, 1, 1 << 31, 0xaaaa_5555, 0x8100_0001] {
            let outs = lock(&f, &s, 128, host as usize, |lane| {
                vec![
                    (Reg::S(0), mask),
                    (Reg::S(1), !mask),
                    (Reg::V(0), mask.rotate_left(lane)),
                    (Reg::V(3), u32::MAX - lane),
                ]
            });
            for (lane, out) in outs.iter().enumerate() {
                let lane = lane as u32;
                let l = lane % 64;
                let acc = u32::MAX - lane;
                assert_eq!(get(out, Reg::V(1)), expected(mask, 7, l, false));
                assert_eq!(get(out, Reg::V(2)), expected(!mask, acc, l, true));
                assert_eq!(
                    get(out, Reg::V(4)),
                    expected(mask.rotate_left(lane), acc, l, false)
                );
                assert_eq!(
                    get(out, Reg::V(5)),
                    expected(mask.rotate_left(lane), acc, l, true)
                );
                assert_eq!(get(out, Reg::V(6)), 5);
                assert_eq!(get(out, Reg::V(7)), u32::from(l > 32));
            }
        }
    }
}

#[test]
fn mbcnt_mask_halves_and_accumulators_are_independent() {
    let lines = [
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] v_mbcnt_lo_u32_b32 v1, vcc_lo, 7",
        "[w64] v_mbcnt_hi_u32_b32 v2, vcc_hi, 9",
        "[w64] v_mbcnt_lo_u32_b32 v4, exec_lo, 5",
        "[w64] v_mbcnt_hi_u32_b32 v5, exec_hi, 7",
        "[w64] v_mbcnt_lo_u32_b32 v6, exec_hi, 0",
        "[w64] v_mbcnt_hi_u32_b32 v7, exec_lo, 0",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        assert_eq!(s.exchange.len(), 6);
        // Two console waves, with physical invocations interleaved between them.
        let order: Vec<_> = (0..128).map(|n| n * 37 % 128).collect();
        let inputs: Vec<_> = order.iter().map(|&l| vec![(Reg::V(0), l % 7)]).collect();
        let out = interp_wave(&f, &s, &inputs, &order, host as usize).unwrap();
        for (out, lane) in out.iter().zip(order) {
            let l = lane % 64;
            let mask = |half: u32| {
                (0..32).fold(0, |m, bit| {
                    let index = lane / 64 * 64 + half * 32 + bit;
                    m | (u32::from(index % 7 > 3) << bit)
                })
            };
            assert_eq!(get(out, Reg::V(1)), expected(mask(0), 7, l, false));
            assert_eq!(get(out, Reg::V(2)), expected(mask(1), 9, l, true));
            assert_eq!(get(out, Reg::V(4)), expected(u32::MAX, 5, l, false));
            assert_eq!(get(out, Reg::V(5)), expected(u32::MAX, 7, l, true));
            assert_eq!(get(out, Reg::V(6)), expected(u32::MAX, 0, l, false));
            assert_eq!(get(out, Reg::V(7)), expected(u32::MAX, 0, l, true));
        }
    }
}

#[test]
fn mbcnt_can_read_a_different_mask_after_lo_or_use_hi_alone() {
    let lines = [
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] v_mbcnt_lo_u32_b32 v3, vcc_lo, 0",
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "[w64] v_mbcnt_hi_u32_b32 v3, vcc_hi, v3",
        "[w64] v_mbcnt_hi_u32_b32 v2, vcc_hi, 9",
        "[w64] v_mbcnt_lo_u32_b32 v1, vcc_hi, 0",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        let out = lock(&f, &s, 64, host as usize, |l| vec![(Reg::V(0), l)]);
        for (l, o) in out.iter().enumerate() {
            let l = l as u32;
            assert_eq!(
                get(o, Reg::V(3)),
                expected(u32::MAX, expected(0xffff_fff0, 0, l, false), l, true)
            );
            assert_eq!(get(o, Reg::V(2)), expected(u32::MAX, 9, l, true));
            assert_eq!(get(o, Reg::V(1)), expected(u32::MAX, 0, l, false));
        }
    }
}

#[test]
fn mbcnt_reconstructs_copied_words_and_mask_accumulators() {
    let lines = [
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] s_mov_b32 s4, vcc_lo",
        "[w64] s_mov_b32 s6, vcc_hi",
        "[w64] v_mbcnt_lo_u32_b32 v4, s6, 0",
        "[w64] v_mbcnt_hi_u32_b32 v5, s4, 1",
        "[w64] v_mbcnt_lo_u32_b32 v1, exec_hi, vcc_hi",
        "[w64] v_mbcnt_hi_u32_b32 v2, vcc_lo, exec_lo",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        let out = lock(&f, &s, 64, host as usize, |l| vec![(Reg::V(0), l % 7)]);
        let lo = (0..32).fold(0, |m, b| m | (u32::from(b % 7 > 3) << b));
        let hi = (0..32).fold(0, |m, b| m | (u32::from((32 + b) % 7 > 3) << b));
        for (l, o) in out.iter().enumerate() {
            let l = l as u32;
            assert_eq!(get(o, Reg::V(4)), expected(hi, 0, l, false));
            assert_eq!(get(o, Reg::V(5)), expected(lo, 1, l, true));
            assert_eq!(get(o, Reg::V(1)), expected(u32::MAX, hi, l, false));
            assert_eq!(get(o, Reg::V(2)), expected(lo, u32::MAX, l, true));
        }
    }
}

#[test]
fn mbcnt_exec_counts_respect_inactive_destinations() {
    let lines = [
        "[w64] v_mov_b32_e32 v1, 0",
        "[w64] v_mov_b32_e32 v2, 0",
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] s_and_saveexec_b64 s[2:3], vcc",
        "[w64] v_mbcnt_lo_u32_b32 v1, exec_lo, 0",
        "[w64] v_mbcnt_hi_u32_b32 v2, exec_hi, 0",
        "[w64] s_mov_b64 exec, s[2:3]",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        for out in lock(&f, &s, 64, host as usize, |l| vec![(Reg::V(0), l)])
            .iter()
            .enumerate()
        {
            let (l, o) = out;
            let l = l as u32;
            assert_eq!(
                get(o, Reg::V(1)),
                if l > 3 {
                    expected(0xffff_fff0, 0, l, false)
                } else {
                    0
                }
            );
            assert_eq!(get(o, Reg::V(2)), expected(u32::MAX, 0, l, true));
        }
    }
}

#[test]
fn mbcnt_uniform_abstract_words_preserve_absent_lane_bits() {
    let lines = [
        "s_cmp_eq_u32 s8, s9",
        "[w64] s_cselect_b64 s[2:3], -1, 0",
        "[w64] v_mbcnt_lo_u32_b32 v1, s2, 0",
        "[w64] v_mbcnt_hi_u32_b32 v2, s3, 0",
        "[w64] s_mov_b64 exec, s[2:3]",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        assert!(s.exchange.is_empty());
        assert!(f
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .filter(|i| i.instr.name().starts_with("v_mbcnt"))
            .all(|i| matches!(i.srcs[0][0], Src::Val(v) if s.masks.is_mask(v))));
        for same in [false, true] {
            for (lane, out) in lock(&f, &s, 36, host as usize, |_| {
                vec![(Reg::S(8), 7), (Reg::S(9), if same { 7 } else { 9 })]
            })
            .iter()
            .enumerate()
            {
                let mask = if same { u32::MAX } else { 0 };
                assert_eq!(get(out, Reg::V(1)), expected(mask, 0, lane as u32, false));
                assert_eq!(get(out, Reg::V(2)), expected(mask, 0, lane as u32, true));
            }
        }
    }
}

#[test]
fn mbcnt_accepts_a_loaded_numeric_mask() {
    let f = pc_func(
        &["[w64] s_mov_b32 s6, 0"],
        &[
            "[w64] s_load_dword s4, s[0:1], s6",
            "[w64] v_mbcnt_lo_u32_b32 v1, s4, 0",
            "[w64] v_mbcnt_hi_u32_b32 v2, s4, 0",
        ],
        1,
    );
    for host in [32, 64] {
        let mut s = structure(&f).unwrap();
        s.exchange = crate::shader::io::refuse_wave(&f, &s, host, false).unwrap();
        assert!(s.exchange.is_empty());
        validate(&translate_wave(&f, &s, 64).unwrap().words);
    }
}

#[test]
fn mbcnt_refuses_unproved_mask_provenance_and_modifiers_precisely() {
    let mixed = [
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] s_cmp_eq_u32 s0, s1",
        "[w64] s_cbranch_scc0 2",
        "[w64] s_mov_b32 s4, vcc_lo",
        "[w64] s_branch 1",
        "[w64] s_mov_b32 s4, vcc_hi",
        "[w64] v_mbcnt_lo_u32_b32 v1, s4, 0",
    ];
    assert_eq!(
        first_cross_lane(&mixed),
        "v_mbcnt_lo_u32_b32 (mask dword provenance is not proved)"
    );
    let mut f = func(&["[w64] v_mbcnt_lo_u32_b32 v1, s0, 0"]);
    f.blocks[0].insts[0].instr.mods.clamp = true;
    let m = crate::shader::structure::type_masks(&f);
    // the structure pass leaves a clamp on the count alone; the table refuses it, having no
    // clamped count to build
    let names: Vec<_> = m.cross_lane.iter().map(|c| c.name.clone()).collect();
    assert!(names.is_empty(), "{names:?}");
    let err = module_of(&f).unwrap_err().to_string();
    assert!(err.contains("v_mbcnt_lo_u32_b32"), "{err}");
}

#[test]
fn mbcnt_numeric_words_need_no_cross_lane_proof_in_divergent_flow() {
    let lines = [
        "[w64] v_mov_b32_e32 v1, 0",
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] s_and_saveexec_b64 s[2:3], vcc",
        "s_cbranch_execz 2",
        "[w64] v_mbcnt_lo_u32_b32 v1, s0, 0",
        "[w64] s_mov_b64 exec, s[2:3]",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        assert!(s.exchange.is_empty());
        for (lane, out) in wave(&f, &s, 64, |l| {
            vec![(Reg::V(0), l), (Reg::S(0), 0x8100_0011)]
        })
        .iter()
        .enumerate()
        {
            let lane = lane as u32;
            assert_eq!(
                get(out, Reg::V(1)),
                if lane > 3 {
                    expected(0x8100_0011, 0, lane, false)
                } else {
                    0
                }
            );
        }
    }
    let mut masked = lines;
    masked[4] = "[w64] v_mbcnt_lo_u32_b32 v1, exec_lo, 0";
    let (f, s) = wave_ok(&masked);
    // the current EXEC counts through the full-subgroup64 rank, never through an exchange
    assert!(s.masks.lanes.values().any(|u| *u == LaneUse::Rank));
    assert!(crate::shader::io::refuse_wave(&f, &s, 32, false).is_err());
    assert!(crate::shader::io::refuse_wave(&f, &s, 64, true).is_err());
    assert!(crate::shader::io::refuse_wave(&f, &s, 64, false).is_ok());
}

#[test]
fn mbcnt_mask_exchange_requires_workgroup_convergence_even_on_64() {
    let (f, s) = wave_ok(&[
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] s_cmp_eq_u32 s0, s1",
        "[w64] s_cbranch_scc0 2",
        "[w64] v_mbcnt_hi_u32_b32 v2, vcc_hi, 0",
    ]);
    for host in [32, 64] {
        let error = crate::shader::io::refuse_wave(&f, &s, host, false)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("mbcnt mask reconstruction without proved workgroup convergence"),
            "{error}"
        );
    }
}

#[test]
fn mbcnt_partial_wave_exec_does_not_invent_upper_bits() {
    let lines = [
        "[w64] v_mbcnt_lo_u32_b32 v6, exec_hi, 0",
        "[w64] v_mbcnt_hi_u32_b32 v7, exec_lo, 0",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        for lanes in [16, 32, 36, 64] {
            validate(&translate_wave(&f, &s, lanes).unwrap().words);
            let lo = if lanes >= 32 {
                u32::MAX
            } else {
                (1 << lanes) - 1
            };
            let hi = if lanes == 64 {
                u32::MAX
            } else {
                (1u32 << lanes.saturating_sub(32)) - 1
            };
            for (lane, out) in lock(&f, &s, lanes, host as usize, |_| vec![])
                .iter()
                .enumerate()
            {
                assert_eq!(get(out, Reg::V(6)), expected(hi, 0, lane as u32, false));
                assert_eq!(get(out, Reg::V(7)), expected(lo, 0, lane as u32, true));
            }
        }
    }
}

#[test]
fn mbcnt_emitted_words_and_masks_match_the_oracle_on_a_device() {
    if !gpu::enabled() {
        return;
    }
    let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = Gpu::new().unwrap();
    let programs = [
        vec![
            "[w64] v_mbcnt_lo_u32_b32 v1, s0, s1",
            "[w64] v_mbcnt_hi_u32_b32 v2, s0, s1",
        ],
        vec![
            "[w64] v_cmp_lt_u32 vcc, 3, v0",
            "[w64] v_mbcnt_lo_u32_b32 v1, exec_hi, vcc_hi",
            "[w64] v_mbcnt_hi_u32_b32 v2, vcc_lo, exec_lo",
        ],
    ];
    for (masks, lines) in programs.iter().enumerate() {
        let (f, s) = prepared(lines, 32);
        let p = translate_wave(&f, &s, 128).unwrap();
        let mut inputs = Vec::new();
        for lane in 0..128 {
            for reg in &p.inputs {
                inputs.push(match *reg {
                    Reg::S(0) => 0x8100_0001u32.rotate_left(lane),
                    Reg::S(1) => u32::MAX - lane,
                    Reg::V(0) => lane % 7,
                    _ => 0,
                });
            }
        }
        let run = gpu
            .load(&p.words, inputs.len(), 128 * p.outputs.len())
            .unwrap();
        let out = run.go(&inputs).unwrap();
        for lane in 0..128 {
            let l = lane % 64;
            let word = |half| {
                (0..32).fold(0, |m, bit| {
                    let index = lane / 64 * 64 + half * 32 + bit;
                    m | (u32::from(index % 7 > 3) << bit)
                })
            };
            for (reg, hi) in [(Reg::V(1), false), (Reg::V(2), true)] {
                let (mask, acc) = if masks == 0 {
                    (0x8100_0001u32.rotate_left(lane), u32::MAX - lane)
                } else if hi {
                    (word(0u32), u32::MAX)
                } else {
                    (u32::MAX, word(1u32))
                };
                let k = p.outputs.iter().position(|o| *o == (reg, false)).unwrap();
                assert_eq!(
                    out[lane as usize * p.outputs.len() + k],
                    expected(mask, acc, l, hi),
                    "program {masks}, lane {lane}, {reg}"
                );
            }
        }
    }
}

#[test]
fn mbcnt_bitwise_masks_keep_their_console_half() {
    for (op, invert) in [
        ("[w64] s_and_b64 s[2:3], exec, vcc", false),
        ("[w64] s_not_b64 s[2:3], vcc", true),
    ] {
        let lines = [
            "[w64] v_cmp_lt_u32 vcc, 3, v0",
            op,
            "[w64] v_mbcnt_lo_u32_b32 v1, s2, 0",
            "[w64] v_mbcnt_hi_u32_b32 v2, s3, 0",
        ];
        for host in [32, 64] {
            let (f, s) = prepared(&lines, host);
            let lo = (0..32).fold(0, |m, b| m | (u32::from((b % 7 > 3) != invert) << b));
            let hi = (0..32).fold(0, |m, b| m | (u32::from(((32 + b) % 7 > 3) != invert) << b));
            for (lane, out) in lock(&f, &s, 64, host as usize, |l| vec![(Reg::V(0), l % 7)])
                .iter()
                .enumerate()
            {
                assert_eq!(get(out, Reg::V(1)), expected(lo, 0, lane as u32, false));
                assert_eq!(get(out, Reg::V(2)), expected(hi, 0, lane as u32, true));
            }
        }
    }
}

#[test]
fn mbcnt_wave32_masks_use_console_order_on_both_host_widths() {
    let lines = [
        "v_cmp_lt_u32_e32 vcc_lo, 3, v0",
        "v_mbcnt_lo_u32_b32 v3, vcc_lo, 0",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        let out = lock(&f, &s, 128, host as usize, |l| vec![(Reg::V(0), l % 32)]);
        for (lane, out) in out.iter().enumerate() {
            assert_eq!(get(out, Reg::V(3)), ((lane % 32) as u32).saturating_sub(4));
        }
    }
}

/// The fallback is exact only with the compute launch contract: logical IDs follow
/// full subgroup32 order and all scalar branches retain wave-wide votes.
fn rank_ok(lines: &[&str]) -> (Func, Structured) {
    let (f, mut s) = wave_ok(lines);
    assert!(s.masks.lanes.values().any(|u| *u == LaneUse::Rank));
    assert!(s
        .branches
        .iter()
        .flatten()
        .all(|b| !matches!(b, BranchKind::Lane(_))));
    for host in [8, 16, 64] {
        let e = crate::shader::io::refuse_wave(&f, &s, host, false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("rank in a mask"), "{e}");
        assert!(
            e.contains("a wave32 program"),
            "the pipeline must retry with required size 32: {e}"
        );
    }
    assert!(crate::shader::io::refuse_wave(&f, &s, 32, true).is_err());
    s.exchange = crate::shader::io::refuse_wave(&f, &s, 32, false).unwrap();
    validate(&translate_wave(&f, &s, 32).unwrap().words);
    assert!(translate_wave(&f, &s, 31).is_err());
    assert!(translate(&f, &s).is_err());
    (f, s)
}

#[test]
fn mbcnt_exec_rank_under_lane_flow_preserves_sparse_console_ranks_and_wraps() {
    let lines = [
        "v_mov_b32_e32 v1, 0",
        "v_cmp_lt_u32_e32 vcc_lo, 3, v0",
        "s_and_saveexec_b32 s2, vcc_lo",
        "s_cbranch_execz 2",
        "v_mbcnt_lo_u32_b32 v1, exec_lo, s0",
        "s_mov_b32 exec_lo, s2",
    ];
    let (f, s) = rank_ok(&lines);
    // Physical local indices can be arbitrarily permuted across waves. The stage assigns
    // logical thread IDs in subgroup order, preserving each logical thread's computation.
    let physical: Vec<_> = (0..256).map(|n| n * 37 % 256).collect();
    for acc in [0u32, 5, u32::MAX - 3] {
        let ins: Vec<_> = (0..256)
            .map(|logical| vec![(Reg::V(0), logical % 7), (Reg::S(0), acc)])
            .collect();
        let out = interp_wave(&f, &s, &ins, &physical, 32).unwrap();
        for (logical, o) in out.iter().enumerate() {
            let logical = logical as u32;
            let before = (logical / 32 * 32..logical).filter(|n| n % 7 > 3).count() as u32;
            let want = if logical % 7 > 3 {
                acc.wrapping_add(before)
            } else {
                0
            };
            assert_eq!(get(o, Reg::V(1)), want, "logical lane {logical}");
        }
    }
}

#[test]
fn mbcnt_exec_rank_inside_a_scalar_loop_keeps_the_last_accumulator() {
    let lines = [
        "v_mov_b32_e32 v1, 0",
        "s_mov_b32 s0, 0",
        "v_cmp_lt_u32_e32 vcc_lo, 3, v0",
        "s_and_saveexec_b32 s2, vcc_lo",
        "s_cbranch_execz 6",
        "v_mbcnt_lo_u32_b32 v1, exec_lo, s0",
        "s_add_u32 s0, s0, 1",
        "s_cmp_lt_u32 s0, 4",
        "s_cbranch_scc1 -5",
        "s_mov_b32 exec_lo, s2",
    ];
    let (f, s) = rank_ok(&lines);
    let out = lock(&f, &s, 32, 32, |l| vec![(Reg::V(0), l)]);
    for (lane, o) in out.iter().enumerate() {
        let want = if lane > 3 { lane as u32 - 4 + 3 } else { 0 };
        assert_eq!(get(o, Reg::V(1)), want, "lane {lane}");
    }
}

#[test]
fn mbcnt_exec_rank_keeps_vcc_branches_wave_wide() {
    let lines = [
        "v_cmp_lt_u32_e32 vcc_lo, 3, v0",
        "s_cbranch_vccz 2",
        "v_mbcnt_lo_u32_b32 v1, exec_lo, 0",
    ];
    let (f, s) = rank_ok(&lines);
    let out = lock(&f, &s, 32, 32, |l| vec![(Reg::V(0), l)]);
    for (lane, o) in out.iter().enumerate() {
        assert_eq!(get(o, Reg::V(1)), lane as u32);
    }
}

#[test]
fn mbcnt_phi_carried_same_half_mask_uses_console_word_reconstruction() {
    let lines = [
        "v_cmp_lt_u32_e32 vcc_lo, 3, v0",
        "s_cmp_eq_u32 s0, s1",
        "s_cbranch_scc0 2",
        "s_mov_b32 s4, vcc_lo",
        "s_branch 1",
        "s_mov_b32 s4, exec_lo",
        "v_mbcnt_lo_u32_b32 v1, s4, 0",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        assert!(s.masks.lanes.values().all(|u| *u != LaneUse::Rank));
        for (s0, s1, bits) in [(1u32, 1u32, 4u32), (1, 2, 0)] {
            let out = lock(&f, &s, 32, host as usize, |l| {
                vec![(Reg::V(0), l), (Reg::S(0), s0), (Reg::S(1), s1)]
            });
            for (lane, o) in out.iter().enumerate() {
                assert_eq!(get(o, Reg::V(1)), (lane as u32).saturating_sub(bits));
            }
        }
    }
}

#[test]
fn mbcnt_non_exec_masks_under_lane_flow_keep_the_convergence_refusal() {
    // These can have set bits on invocations absent from the host branch: no ballot rank.
    for operand in ["s4", "vcc_lo"] {
        let mb = format!("v_mbcnt_lo_u32_b32 v1, {operand}, 40");
        let lines = [
            "v_cmp_lt_u32_e32 vcc_lo, 3, v0",
            "s_mov_b32 s4, exec_lo",
            "s_and_saveexec_b32 s2, vcc_lo",
            "s_cbranch_execz 2",
            &mb,
            "s_mov_b32 exec_lo, s2",
        ];
        let (f, s) = wave_ok(&lines);
        assert!(s.masks.lanes.values().all(|u| *u != LaneUse::Rank));
        for host in [32, 64] {
            let e = crate::shader::io::refuse_wave(&f, &s, host, false)
                .unwrap_err()
                .to_string();
            assert!(e.contains("mbcnt mask reconstruction"), "{e}");
        }
    }
}

#[test]
fn mbcnt_wave64_bitwise_compaction_pair_structures_but_does_not_fake_a_rank() {
    for swapped in [false, true] {
        let and = if swapped {
            "[w64] s_and_b64 s[4:5], vcc, exec"
        } else {
            "[w64] s_and_b64 s[4:5], exec, vcc"
        };
        let lines = [
            "[w64] v_cmp_lt_u32 vcc, 3, v0",
            and,
            "[w64] s_and_saveexec_b64 s[2:3], vcc",
            "s_cbranch_execz 4",
            "[w64] v_mbcnt_lo_u32_b32 v10, s4, 0",
            "[w64] v_mbcnt_hi_u32_b32 v10, s5, v10",
            "[w64] s_mov_b64 exec, s[2:3]",
        ];
        let (f, s) = wave_ok(&lines);
        assert_eq!(
            s.masks
                .lanes
                .values()
                .filter(|u| matches!(u, LaneUse::MbcntMask { .. }))
                .count(),
            2
        );
        assert!(s.masks.lanes.values().all(|u| *u != LaneUse::Rank));
        for host in [32, 64] {
            assert!(crate::shader::io::refuse_wave(&f, &s, host, false).is_err());
        }
    }
}

/// A wave64 count of the current EXEC (copied to SGPRs first, as a waterfall loop does) is exact
/// only with the compute launch contract: logical IDs follow full subgroup64 order.
fn rank64_ok(lines: &[&str]) -> (Func, Structured) {
    let (f, mut s) = wave_ok(lines);
    let ranks = s
        .masks
        .lanes
        .values()
        .filter(|u| **u == LaneUse::Rank)
        .count();
    assert_eq!(ranks, 2, "{:?}", s.masks.lanes);
    for host in [8, 16, 32] {
        let e = crate::shader::io::refuse_wave(&f, &s, host, false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("rank in a mask"), "{e}");
        assert!(e.contains("a wave64 program"), "{e}");
    }
    assert!(crate::shader::io::refuse_wave(&f, &s, 64, true).is_err());
    s.exchange = crate::shader::io::refuse_wave(&f, &s, 64, false).unwrap();
    validate(&translate_wave(&f, &s, 64).unwrap().words);
    assert!(translate_wave(&f, &s, 63).is_err());
    assert!(translate(&f, &s).is_err());
    (f, s)
}

#[test]
fn mbcnt_wave64_exec_rank_counts_both_halves_in_subgroup_order() {
    let lines = [
        "v_mov_b32_e32 v1, 0",
        "s_mov_b32 s0, 0",
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] s_and_saveexec_b64 s[2:3], vcc",
        "s_cbranch_execz 8",
        "[w64] s_mov_b64 s[18:19], exec",
        "[w64] v_mbcnt_lo_u32_b32 v1, s18, s0",
        "[w64] v_mbcnt_hi_u32_b32 v1, s19, v1",
        "s_add_u32 s0, s0, 1",
        "s_cmp_lt_u32 s0, 4",
        "s_cbranch_scc1 -8",
        "[w64] s_mov_b64 exec, s[2:3]",
    ];
    let (f, s) = rank64_ok(&lines);
    // Physical local indices are permuted: the stage assigns logical IDs in subgroup order.
    let physical: Vec<_> = (0..128).map(|n| n * 37 % 128).collect();
    let ins: Vec<_> = (0..128)
        .map(|logical| vec![(Reg::V(0), logical % 7)])
        .collect();
    let out = interp_wave(&f, &s, &ins, &physical, 64).unwrap();
    for (logical, o) in out.iter().enumerate() {
        let logical = logical as u32;
        let before = (logical / 64 * 64..logical).filter(|n| n % 7 > 3).count() as u32;
        // the last of four iterations leaves the accumulator 3
        let want = if logical % 7 > 3 { 3 + before } else { 0 };
        assert_eq!(get(o, Reg::V(1)), want, "logical lane {logical}");
    }
}

#[test]
fn mbcnt_wave64_exec_rank_stays_refused_for_other_masks_and_modifiers() {
    for line in [
        // a mask that is not the current EXEC (its bits may belong to absent lanes)
        "[w64] v_mbcnt_lo_u32_b32 v1, s4, 0",
        // a high count of the low dword
        "[w64] v_mbcnt_hi_u32_b32 v1, s18, 0",
    ] {
        let lines = [
            "[w64] v_cmp_lt_u32 vcc, 3, v0",
            "[w64] s_and_b64 s[4:5], vcc, exec",
            "[w64] s_and_saveexec_b64 s[2:3], vcc",
            "s_cbranch_execz 4",
            "[w64] s_mov_b64 s[18:19], exec",
            line,
            "[w64] s_mov_b64 exec, s[2:3]",
        ];
        let (f, s) = wave_ok(&lines);
        assert!(
            s.masks.lanes.values().all(|u| *u != LaneUse::Rank),
            "{line}"
        );
        for host in [32, 64] {
            assert!(crate::shader::io::refuse_wave(&f, &s, host, false).is_err());
        }
    }
}

#[test]
fn mbcnt_exec_rank_and_numeric_count_share_logical_console_indices() {
    let lines = [
        "v_mbcnt_lo_u32_b32 v5, -1, 0",
        "v_cmp_lt_u32_e32 vcc_lo, 3, v0",
        "s_and_saveexec_b32 s2, vcc_lo",
        "s_cbranch_execz 2",
        "v_mbcnt_lo_u32_b32 v1, exec_lo, 0",
        "s_mov_b32 exec_lo, s2",
    ];
    let (f, s) = rank_ok(&lines);
    let order: Vec<_> = (0..32).rev().collect();
    let ins: Vec<_> = (0..32).map(|l| vec![(Reg::V(0), l)]).collect();
    let out = interp_wave(&f, &s, &ins, &order, 32).unwrap();
    for (lane, o) in out.iter().enumerate() {
        assert_eq!(get(o, Reg::V(5)), lane as u32);
        if lane > 3 {
            assert_eq!(get(o, Reg::V(1)), lane as u32 - 4);
        }
    }
}

#[test]
fn mbcnt_emitted_exec_rank_matches_console_order_on_full_subgroup32() {
    if !gpu::enabled() {
        return;
    }
    let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = Gpu::new().unwrap();
    if let Err(e) = gpu.subgroups.full_size(32) {
        eprintln!("full subgroup32 execution unavailable: {e}");
        return;
    }
    let lines = [
        "v_mov_b32_e32 v1, 0",
        "v_mbcnt_lo_u32_b32 v5, -1, 0",
        "v_cmp_lt_u32_e32 vcc_lo, 3, v0",
        "s_and_saveexec_b32 s2, vcc_lo",
        "s_cbranch_execz 2",
        "v_mbcnt_lo_u32_b32 v1, exec_lo, s0",
        "s_mov_b32 exec_lo, s2",
    ];
    let (f, s) = rank_ok(&lines);
    let p = translate_wave(&f, &s, 32).unwrap();
    let rank = p
        .outputs
        .iter()
        .position(|o| *o == (Reg::V(1), false))
        .unwrap();
    let lane = p
        .outputs
        .iter()
        .position(|o| *o == (Reg::V(5), false))
        .unwrap();
    let run = gpu
        .load_full_wave32(&p.words, 32 * p.inputs.len(), 32 * p.outputs.len())
        .unwrap();
    for first in [4u32, 17, 31, 32] {
        let mut inputs = Vec::new();
        for physical in 0..32 {
            for reg in &p.inputs {
                inputs.push(match reg {
                    Reg::V(0) => {
                        if physical >= first {
                            10
                        } else {
                            0
                        }
                    }
                    Reg::S(0) => u32::MAX - 3,
                    _ => 0,
                });
            }
        }
        let out = run.go(&inputs).unwrap();
        let rows: Vec<_> = out.chunks(p.outputs.len()).collect();
        let mut ids: Vec<_> = rows.iter().map(|r| r[lane]).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..32).collect::<Vec<_>>());
        for (physical, row) in rows.iter().enumerate() {
            let before = rows
                .iter()
                .enumerate()
                .filter(|(k, other)| *k as u32 >= first && other[lane] < row[lane])
                .count() as u32;
            let want = if physical as u32 >= first {
                (u32::MAX - 3).wrapping_add(before)
            } else {
                0
            };
            assert_eq!(
                row[rank], want,
                "physical {physical}, console {}, first {first}",
                row[lane]
            );
        }
    }
}

#[test]
fn mbcnt_emitted_wave64_exec_rank_matches_console_order_on_full_subgroup64() {
    if !gpu::enabled() {
        return;
    }
    let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = Gpu::new().unwrap();
    if let Err(e) = gpu.subgroups.full_size(64) {
        eprintln!("full subgroup64 execution unavailable: {e}");
        return;
    }
    let lines = [
        "v_mov_b32_e32 v1, 0",
        "v_mbcnt_lo_u32_b32 v5, -1, 0",
        "[w64] v_mbcnt_hi_u32_b32 v5, -1, v5",
        "s_mov_b32 s0, 0",
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] s_and_saveexec_b64 s[2:3], vcc",
        "s_cbranch_execz 8",
        "[w64] s_mov_b64 s[18:19], exec",
        "[w64] v_mbcnt_lo_u32_b32 v1, s18, s0",
        "[w64] v_mbcnt_hi_u32_b32 v1, s19, v1",
        "s_add_u32 s0, s0, 1",
        "s_cmp_lt_u32 s0, 4",
        "s_cbranch_scc1 -8",
        "[w64] s_mov_b64 exec, s[2:3]",
    ];
    let (f, s) = rank64_ok(&lines);
    let p = translate_wave(&f, &s, 64).unwrap();
    let rank = p
        .outputs
        .iter()
        .position(|o| *o == (Reg::V(1), false))
        .unwrap();
    let lane = p
        .outputs
        .iter()
        .position(|o| *o == (Reg::V(5), false))
        .unwrap();
    let run = gpu
        .load_full_wave64(&p.words, 64 * p.inputs.len(), 64 * p.outputs.len())
        .unwrap();
    for first in [4u32, 17, 33, 63, 64] {
        let mut inputs = Vec::new();
        for physical in 0..64 {
            for reg in &p.inputs {
                inputs.push(u32::from(*reg == Reg::V(0) && physical >= first) * 10);
            }
        }
        let out = run.go(&inputs).unwrap();
        let rows: Vec<_> = out.chunks(p.outputs.len()).collect();
        let mut ids: Vec<_> = rows.iter().map(|r| r[lane]).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..64).collect::<Vec<_>>());
        for (physical, row) in rows.iter().enumerate() {
            let before = rows
                .iter()
                .enumerate()
                .filter(|(k, other)| *k as u32 >= first && other[lane] < row[lane])
                .count() as u32;
            let want = if physical as u32 >= first {
                3 + before
            } else {
                0
            };
            assert_eq!(
                row[rank], want,
                "physical {physical}, console {}, first {first}",
                row[lane]
            );
        }
    }
}

#[test]
fn mbcnt_paired_mask_loop_phis_keep_both_halves_and_reject_a_mixed_backedge() {
    let lines = [
        "[w64] v_cmp_lt_u32 vcc, 3, v0",
        "[w64] s_mov_b64 s[4:5], exec",
        "s_mov_b32 s0, 0",
        "[w64] s_and_b64 s[4:5], s[4:5], vcc",
        "s_add_u32 s0, s0, 1",
        "s_cmp_lt_u32 s0, 4",
        "s_cbranch_scc1 -4",
        "[w64] v_mbcnt_lo_u32_b32 v10, s4, 0",
        "[w64] v_mbcnt_hi_u32_b32 v10, s5, v10",
    ];
    for host in [32, 64] {
        let (f, s) = prepared(&lines, host);
        assert_eq!(
            s.masks
                .lanes
                .values()
                .filter(|u| matches!(u, LaneUse::MbcntMask { .. }))
                .count(),
            2
        );
        let out = lock(&f, &s, 64, host as usize, |lane| vec![(Reg::V(0), lane)]);
        for (lane, o) in out.iter().enumerate() {
            assert_eq!(get(o, Reg::V(10)), (lane as u32).saturating_sub(4));
        }
    }
    let mut wqm = lines.to_vec();
    wqm.insert(1, "[w64] s_and_saveexec_b64 s[2:3], vcc");
    wqm.insert(2, "[w64] s_wqm_b64 exec, exec");
    assert!(!crate::shader::structure::type_masks(&func(&wqm))
        .cross_lane
        .is_empty());

    let mut f = func(&lines);
    // Corrupt the external high-half input, keeping the pair's cyclic backedge intact.
    let block = f
        .blocks
        .iter()
        .position(|b| b.phis.iter().any(|p| p.reg == Reg::S(4)))
        .unwrap();
    let lo = f.blocks[block]
        .phis
        .iter()
        .find(|p| p.reg == Reg::S(4))
        .unwrap()
        .args
        .clone();
    let hi = f.blocks[block]
        .phis
        .iter_mut()
        .find(|p| p.reg == Reg::S(5))
        .unwrap();
    hi.args[0].1 = lo[0].1;
    assert!(!crate::shader::structure::type_masks(&f)
        .cross_lane
        .is_empty());
}
