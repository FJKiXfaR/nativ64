use super::*;

pub(super) fn reduction(op: &str, identity: &str) -> Vec<String> {
    let mut lines = vec![
        "[w64] s_or_saveexec_b64 s[4:5], -1".into(),
        format!("[w64] v_cndmask_b32_e64 v1, {identity}, v0, s[4:5]"),
    ];
    for control in [
        "quad_perm:[1,0,3,2]",
        "quad_perm:[2,3,0,1]",
        "row_half_mirror",
        "row_mirror",
    ] {
        lines.push(format!(
            "{op}_dpp v1, v1, v1 {control} row_mask:0xf bank_mask:0xf fi:1"
        ));
    }
    lines.extend([
        "v_permlanex16_b32 v2, v1, 0, 0".into(),
        format!("{op}_e32 v1, v1, v2"),
        "[w64] v_readlane_b32 s6, v1, 0".into(),
        format!("{op}_e32 v1, s6, v1"),
        "[w64] s_mov_b64 exec, s[4:5]".into(),
        "[w64] v_readlane_b32 s7, v1, 63".into(),
        "v_mov_b32_e32 v3, s7".into(),
    ]);
    lines
}

fn exchanged(lines: &[&str], lanes: u32) -> (Func, Structured) {
    let (f, mut s) = wave_ok(lines);
    s.exchange = crate::shader::io::refuse_wave(&f, &s, 32, false).unwrap();
    assert!(!s.cooperative);
    validate(&translate_wave(&f, &s, lanes).unwrap().words);
    (f, s)
}

#[test]
fn crosslane_counts_reconstruct_both_mask_words_in_console_order() {
    let lines = [
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "[w64] s_mov_b64 s[8:9], vcc",
        "[w64] s_bcnt1_i32_b64 s6, s[8:9]",
        "[w64] s_and_saveexec_b64 s[2:3], vcc",
        "[w64] s_bcnt1_i32_b64 s7, exec",
        "[w64] s_mov_b64 exec, s[2:3]",
        "v_mov_b32_e32 v5, s7",
    ];
    for lanes in [32, 48, 64, 96, 128] {
        let (f, s) = exchanged(&lines, lanes);
        // Independent waves interleaved even within the physical subgroups.
        let order: Vec<_> = (0..lanes).map(|k| k * 37 % lanes).collect();
        for first in [0, 31, 32, 63, 64] {
            let input = |lane: u32| {
                let selected = if lane < 64 {
                    lane >= first
                } else {
                    lane.is_multiple_of(3)
                };
                vec![(V0, if selected { 100 } else { 0 })]
            };
            let inputs: Vec<_> = order.iter().map(|&l| input(l)).collect();
            let outs = interp_wave(&f, &s, &inputs, &order, 32).unwrap();
            for (out, &lane) in outs.iter().zip(&order) {
                let base = lane / 64 * 64;
                let want = (base..(base + 64).min(lanes))
                    .filter(|&l| input(l)[0].1 > 31)
                    .count() as u32;
                assert_eq!(get(out, Reg::S(6)), want);
                assert_eq!(get(out, Reg::S(7)), want);
                assert_eq!(get(out, Reg::V(5)), want);
            }
        }
    }
}

#[test]
fn crosslane_integer_reductions_preserve_masks_extremes_and_wave_boundaries() {
    for (name, identity, op) in [
        ("v_add_nc_u32", "0", WaveOp::IAdd),
        ("v_min_u32", "-1", WaveOp::UMin),
        ("v_max_u32", "0", WaveOp::UMax),
        ("v_min_i32", "0x7fffffff", WaveOp::SMin),
        ("v_max_i32", "0x80000000", WaveOp::SMax),
        ("v_and_b32", "-1", WaveOp::And),
        ("v_or_b32", "0", WaveOp::Or),
        ("v_xor_b32", "0", WaveOp::Xor),
    ] {
        let mut lines = vec![
            "[w64] v_cmp_lt_u32 vcc, 3, v0".to_string(),
            "[w64] s_and_saveexec_b64 s[2:3], vcc".into(),
        ];
        lines.extend(reduction(name, identity));
        let lines: Vec<_> = lines.iter().map(String::as_str).collect();
        let (f, s) = exchanged(&lines, 128);
        assert!(
            s.masks.lanes.iter().any(|(at, use_)| matches!(use_,
            LaneUse::WaveOut { op: got, scan: Scan::Reduce, .. } if *got == op)
                && s.exchange.contains(at)),
            "{name}"
        );
        let order: Vec<_> = (0..128).map(|k| k * 37 % 128).collect();
        let value = |l: u32| [0, 1, u32::MAX, 0x8000_0000, 0x7fff_ffff, 7, l][l as usize % 7];
        let inputs: Vec<_> = order.iter().map(|&l| vec![(V0, value(l))]).collect();
        let outs = interp_wave(&f, &s, &inputs, &order, 32).unwrap();
        for (out, &lane) in outs.iter().zip(&order) {
            let base = lane / 64 * 64;
            let want = (base..base + 64)
                .filter(|&l| value(l) > 3)
                .map(value)
                .fold(super::identity(op), |a, b| group_step(op, a, b));
            assert_eq!(get(out, Reg::S(7)), want, "{name}, lane {lane}");
            assert_eq!(get(out, Reg::V(3)), if value(lane) > 3 { want } else { 0 });
        }
    }
}

#[test]
fn crosslane_prefixes_use_console_order_across_the_subgroup_boundary() {
    let lines = cooperative::cooperative_sum_section();
    let (f, s) = exchanged(&lines, 128);
    let order: Vec<_> = (0..128).map(|k| k * 37 % 128).collect();
    let value = |l: u32| u32::MAX - l;
    let inputs: Vec<_> = order.iter().map(|&l| vec![(V0, value(l))]).collect();
    let outs = interp_wave(&f, &s, &inputs, &order, 32).unwrap();
    for (out, &lane) in outs.iter().zip(&order) {
        let base = lane / 64 * 64;
        let prefix = (base..=lane).map(value).fold(0u32, u32::wrapping_add);
        let total = (base..base + 64).map(value).fold(0u32, u32::wrapping_add);
        assert_eq!(get(out, Reg::V(4)), prefix);
        assert_eq!(get(out, Reg::V(5)), total);
    }
}

#[test]
fn crosslane_exclusive_prefix_keeps_lane_zero_identity_and_wrapping() {
    let mut lines = cooperative::WAVE64_PREFIX_SUM.to_vec();
    lines.push("v_mov_b32_e32 v4, v2");
    let (f, s) = exchanged(&lines, 128);
    let value = |l: u32| u32::MAX - l;
    for (lane, out) in lock(&f, &s, 128, 32, |l| vec![(V0, value(l))])
        .iter()
        .enumerate()
    {
        let lane = lane as u32;
        let want = (lane / 64 * 64..lane)
            .map(value)
            .fold(0u32, u32::wrapping_add);
        assert_eq!(get(out, Reg::V(4)), want);
    }
}

#[test]
fn crosslane_keeps_unproved_convergence_and_float_reassociation_refused() {
    for inner in [
        "[w64] s_bcnt1_i32_b64 s4, vcc",
        "[w64] s_bcnt1_i32_b64 s4, exec",
    ] {
        let lines = [
            "[w64] v_cmp_lt_u32 vcc, 31, v0",
            "s_cmp_eq_u32 s0, 0",
            "s_cbranch_scc1 1",
            inner,
        ];
        let (f, s) = wave_ok(&lines);
        assert!(crate::shader::io::refuse_wave(&f, &s, 32, false).is_err());
    }
    let lines = cooperative::cooperative_sum_section();
    let (f, mut s) = wave_ok(&lines);
    for use_ in s.masks.lanes.values_mut() {
        if let LaneUse::WaveOut { op, .. } = use_ {
            *op = WaveOp::FAdd;
        }
    }
    assert!(crate::shader::io::refuse_wave(&f, &s, 32, false).is_err());
}

#[test]
fn crosslane_emitted_exchanges_match_full_console_waves_on_subgroup32() {
    if !gpu::enabled() {
        return;
    }
    let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = Gpu::new().unwrap();
    if let Err(e) = gpu.subgroups.full_size(32) {
        eprintln!("full subgroup32 execution unavailable: {e}");
        return;
    }
    let mut programs = vec![vec![
        "[w64] v_cmp_lt_u32 vcc, 31, v0".into(),
        "[w64] s_bcnt1_i32_b64 s4, vcc".into(),
    ]];
    for half in ["lo", "hi"] {
        programs.push(vec![
            "[w64] v_cmp_lt_u32 vcc, 31, v0".into(),
            format!("s_bcnt1_i32_b32 s4, vcc_{half}"),
        ]);
        programs.push(vec![
            "[w64] v_cmp_lt_u32 vcc, 31, v0".into(),
            format!("s_mov_b32 s0, vcc_{half}"),
            "s_bcnt1_i32_b32 s2, s0".into(),
        ]);
    }
    for (name, identity) in [
        ("v_add_nc_u32", "0"),
        ("v_min_u32", "-1"),
        ("v_max_u32", "0"),
        ("v_min_i32", "0x7fffffff"),
        ("v_max_i32", "0x80000000"),
        ("v_and_b32", "-1"),
        ("v_or_b32", "0"),
        ("v_xor_b32", "0"),
    ] {
        programs.push(reduction(name, identity));
    }
    programs.push(
        cooperative::cooperative_sum_section()
            .iter()
            .map(|s| s.to_string())
            .collect(),
    );
    for (case, lines) in programs.iter().enumerate() {
        let lines: Vec<_> = lines.iter().map(String::as_str).collect();
        let (f, s) = exchanged(&lines, 128);
        let p = translate_wave(&f, &s, 128).unwrap();
        let run = gpu
            .load_full_wave32(&p.words, 128 * p.inputs.len(), 128 * p.outputs.len())
            .unwrap();
        for first in [0u32, 31, 32, 63, 64] {
            let input = |l: u32| {
                vec![(
                    V0,
                    if l % 64 < first {
                        0
                    } else {
                        [1, 100, u32::MAX, 0x8000_0000, 0x7fff_ffff, l][l as usize % 6]
                    },
                )]
            };
            let ins: Vec<_> = (0..128)
                .flat_map(|l| {
                    p.inputs.iter().map(move |reg| {
                        input(l)
                            .iter()
                            .find(|(r, _)| r == reg)
                            .map_or(0, |(_, x)| *x)
                    })
                })
                .collect();
            let got = run.go(&ins).unwrap();
            let want = lock(&f, &s, 128, 32, input);
            for (lane, out) in want.iter().enumerate() {
                for (k, key) in p.outputs.iter().enumerate() {
                    // Section temporaries are intentionally elided by both backends.
                    if let Some(expected) = out.get(key) {
                        assert_eq!(
                            got[lane * p.outputs.len() + k],
                            *expected,
                            "case {case}, first {first}, lane {lane}, {key:?}"
                        );
                    }
                }
            }
        }
    }
}

// A current-EXEC rank in a scalar loop, originally requiring a native wave64.
pub(super) const RANK_LOOP: [&str; 12] = [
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

fn cooperative_rank() -> (Func, Structured) {
    let (f, mut s) = wave_ok(&RANK_LOOP);
    assert_eq!(
        s.masks
            .lanes
            .values()
            .filter(|u| **u == LaneUse::Rank)
            .count(),
        2
    );
    crate::shader::structure::cooperate_waves(&f, &mut s);
    assert!(!s.masks.lanes.values().any(|u| *u == LaneUse::Rank));
    s.exchange.extend(s.masks.lanes.keys().copied());
    s.exchange.extend(f.blocks.iter().map(|b| b.at));
    (f, s)
}

#[test]
fn crosslane_cooperative_exec_rank_counts_console_halves_in_scalar_loops() {
    let (f, s) = cooperative_rank();
    for count in [36, 64, 128] {
        validate(&translate_wave(&f, &s, count).unwrap().words);
        let order: Vec<_> = (0..count).map(|k| k * 37 % count).collect();
        for first in [0u32, 31, 32, 63, 64] {
            let active = |l: u32| l % 64 >= first;
            let ins: Vec<_> = order
                .iter()
                .map(|&l| vec![(V0, if active(l) { 100 } else { 0 })])
                .collect();
            let out = interp_wave(&f, &s, &ins, &order, 32).unwrap();
            for (out, &lane) in out.iter().zip(&order) {
                let before = (lane / 64 * 64..lane).filter(|&l| active(l)).count() as u32;
                assert_eq!(
                    get(out, Reg::V(1)),
                    if active(lane) { 3 + before } else { 0 }
                );
            }
        }
    }
}

#[test]
fn crosslane_emitted_cooperative_rank_handles_different_waves_on_subgroup32() {
    if !gpu::enabled() {
        return;
    }
    let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = Gpu::new().unwrap();
    if let Err(e) = gpu.subgroups.full_size(32) {
        eprintln!("full subgroup32 execution unavailable: {e}");
        return;
    }
    let (f, s) = cooperative_rank();
    for lanes in [64, 128] {
        let p = translate_wave(&f, &s, lanes).unwrap();
        validate(&p.words);
        let run = gpu
            .load_full_wave32(
                &p.words,
                lanes as usize * p.inputs.len(),
                lanes as usize * p.outputs.len(),
            )
            .unwrap();
        let result = p
            .outputs
            .iter()
            .position(|key| *key == (Reg::V(1), false))
            .unwrap();
        for first in [0u32, 17, 31, 32, 63, 64] {
            let active = |l: u32| l % 64 >= if l < 64 { first } else { (first + 17) % 65 };
            let ins: Vec<_> = (0..lanes)
                .flat_map(|l| {
                    p.inputs
                        .iter()
                        .map(move |reg| if *reg == V0 && active(l) { 100 } else { 0 })
                })
                .collect();
            let out = run.go(&ins).unwrap();
            for l in 0..lanes {
                let before = (l / 64 * 64..l).filter(|&k| active(k)).count() as u32;
                let want = if active(l) { 3 + before } else { 0 };
                assert_eq!(
                    out[l as usize * p.outputs.len() + result],
                    want,
                    "{lanes} lanes, first={first}, lane={l}"
                );
            }
        }
    }
}

#[test]
fn crosslane_word_counts_keep_their_console_half_in_partial_and_shuffled_waves() {
    for half in 0u32..2 {
        let word = if half == 0 { "lo" } else { "hi" };
        for copied in [false, true] {
            let mut lines = vec!["[w64] v_cmp_lt_u32 vcc, 31, v0".to_string()];
            if copied {
                lines.push(format!("s_mov_b32 s0, vcc_{word}"));
                lines.push("s_bcnt1_i32_b32 s2, s0".into());
            } else {
                lines.push(format!("s_bcnt1_i32_b32 s4, vcc_{word}"));
            }
            let lines: Vec<_> = lines.iter().map(String::as_str).collect();
            for lanes in [1, 31, 32, 33, 48, 64, 96, 128] {
                let (f, s) = exchanged(&lines, lanes);
                let order: Vec<_> = (0..lanes).map(|k| k * 37 % lanes).collect();
                for first in [0u32, 17, 31, 32, 63, 64] {
                    let active = |l: u32| l % 64 >= if l < 64 { first } else { (first + 17) % 65 };
                    let inputs: Vec<_> = order
                        .iter()
                        .map(|&l| vec![(V0, if active(l) { 100 } else { 0 })])
                        .collect();
                    let outs = interp_wave(&f, &s, &inputs, &order, 32).unwrap();
                    for (out, &lane) in outs.iter().zip(&order) {
                        let base = lane / 64 * 64 + half * 32;
                        let want = (base..(base + 32).min(lanes))
                            .filter(|&l| active(l))
                            .count() as u32;
                        assert_eq!(get(out, Reg::S(if copied { 2 } else { 4 })), want,
                            "half={half}, copied={copied}, lanes={lanes}, first={first}, lane={lane}");
                    }
                }
            }
        }
    }
}

#[test]
fn crosslane_word_count_refuses_a_phi_that_switches_console_halves() {
    let lines = [
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "s_cmp_eq_u32 s1, 0",
        "s_cbranch_scc1 2",
        "s_mov_b32 s0, vcc_lo",
        "s_branch 1",
        "s_mov_b32 s0, vcc_hi",
        "s_bcnt1_i32_b32 s2, s0",
    ];
    let (f, s) = wave_ok(&lines);
    assert!(crate::shader::io::refuse_wave(&f, &s, 32, false).is_err());
    let reason = crate::shader::structure::cooperative_mask_refusal(&f, &s).unwrap();
    assert!(reason.what.contains("canonical console low/high words"));
}

/// A wave64 reduction as the compiler writes it with DPP8 instead of `quad_perm`: rows of 16
/// combine by `dpp8` and `row_mirror`, the two rows of each half by `v_permlanex16`, then the
/// upper half's total read at lane 32 joins every lane and lane 0 gives the wave's.
fn dpp8_reduction(op: &str, identity: &str) -> Vec<String> {
    let mut lines = vec![
        "[w64] s_or_saveexec_b64 s[4:5], -1".into(),
        format!("[w64] v_cndmask_b32_e64 v1, {identity}, v0, s[4:5]"),
    ];
    for control in [
        "dpp8:[1,0,3,2,5,4,7,6]",
        "dpp8:[2,2,0,0,6,6,4,4]",
        "dpp8:[4,4,4,4,0,0,0,0]",
        "row_mirror row_mask:0xf bank_mask:0xf bound_ctrl:1",
    ] {
        lines.push(format!("{op}_dpp v1, v1, v1 {control}"));
    }
    lines.extend([
        "v_permlanex16_b32 v2, v1, 0, 0".into(),
        format!("{op}_e32 v1, v2, v1"),
        "[w64] v_readlane_b32 s6, v1, 32".into(),
        format!("{op}_e32 v1, s6, v1"),
        "[w64] v_readlane_b32 s7, v1, 0".into(),
        "[w64] s_mov_b64 exec, s[4:5]".into(),
        "v_mov_b32_e32 v3, s7".into(),
    ]);
    lines
}

#[test]
fn crosslane_dpp8_reduction_read_at_lane_zero_is_the_wave_total() {
    for (name, identity, op) in [
        ("v_min_u32", "-1", WaveOp::UMin),
        ("v_max_u32", "0", WaveOp::UMax),
        ("v_or_b32", "0", WaveOp::Or),
        ("v_add_nc_u32", "0", WaveOp::IAdd),
    ] {
        let mut lines = vec![
            "[w64] v_cmp_lt_u32 vcc, 3, v0".to_string(),
            "[w64] s_and_saveexec_b64 s[2:3], vcc".into(),
        ];
        lines.extend(dpp8_reduction(name, identity));
        let lines: Vec<_> = lines.iter().map(String::as_str).collect();
        let (f, s) = exchanged(&lines, 128);
        let order: Vec<_> = (0..128).map(|k| k * 37 % 128).collect();
        let value = |l: u32| [0, 1, u32::MAX, 0x8000_0000, 0x7fff_ffff, 7, l][l as usize % 7];
        let inputs: Vec<_> = order.iter().map(|&l| vec![(V0, value(l))]).collect();
        let outs = interp_wave(&f, &s, &inputs, &order, 32).unwrap();
        for (out, &lane) in outs.iter().zip(&order) {
            let base = lane / 64 * 64;
            let want = (base..base + 64)
                .filter(|&l| value(l) > 3)
                .map(value)
                .fold(super::identity(op), |a, b| group_step(op, a, b));
            assert_eq!(get(out, Reg::S(7)), want, "{name}, lane {lane}");
        }
    }
}

#[test]
fn crosslane_back_to_back_prefix_sums_reuse_their_temporary() {
    // the second section's `v_permlanex16` keeps the first one's v3 in the lanes EXEC skips:
    // an old value nothing reads, not an output of the first section
    let mut lines = cooperative::WAVE64_PREFIX_SUM.to_vec();
    lines.push("v_mov_b32_e32 v4, v2");
    lines.push("v_mov_b32_e32 v0, v4");
    lines.extend(cooperative::WAVE64_PREFIX_SUM);
    lines.push("v_mov_b32_e32 v5, v2");
    let (f, s) = exchanged(&lines, 128);
    let value = |l: u32| u32::MAX - l;
    for (lane, out) in lock(&f, &s, 128, 32, |l| vec![(V0, value(l))])
        .iter()
        .enumerate()
    {
        let lane = lane as u32;
        let base = lane / 64 * 64;
        let first = |l: u32| (base..l).map(value).fold(0u32, u32::wrapping_add);
        let want = (base..lane).map(first).fold(0u32, u32::wrapping_add);
        assert_eq!(get(out, Reg::V(4)), first(lane));
        assert_eq!(get(out, Reg::V(5)), want, "lane {lane}");
    }
}
