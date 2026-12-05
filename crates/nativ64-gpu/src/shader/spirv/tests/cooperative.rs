use super::*;

/// The reference executes the ISA's scalar branch once for the whole console wave.
/// The host implementation additionally keeps dormant console waves at every barrier.
fn cooperative_program(lines: &[&str]) -> (Func, Structured, Structured) {
    let (f, mut reference) = wave_ok(lines);
    crate::shader::structure::cooperate_waves(&f, &mut reference);
    reference.exchange.extend(f.blocks.iter().map(|b| b.at));
    let mut cooperative = reference.clone();
    cooperative.cooperative = true;
    cooperative
        .exchange
        .extend(cooperative.masks.lanes.keys().copied());
    (f, reference, cooperative)
}

/// HLSL `WaveIsFirstLane` as the console compiler writes it for a wave64, the elected lane
/// writing a value under the compare's EXEC.
const WAVE64_FIRST_ACTIVE: [&str; 10] = [
    "[w64] v_cmp_lt_u32 vcc, 3, v0",
    "[w64] s_and_saveexec_b64 s[2:3], vcc",
    "v_mbcnt_lo_u32_b32 v1, -1, 0",
    "[w64] s_ff1_i32_b64 s4, exec",
    "v_mbcnt_hi_u32_b32 v1, -1, v1",
    "v_mov_b32 v2, 0",
    "[w64] v_cmpx_eq_u32 s4, v1",
    "v_mov_b32 v2, 1",
    "[w64] s_mov_b64 exec, s[2:3]",
    "v_mov_b32 v3, v2",
];

fn first_active_counts(st: &Structured) -> (usize, usize) {
    let n = |want: LaneUse| st.masks.lanes.values().filter(|u| **u == want).count();
    (n(LaneUse::FirstActive), n(LaneUse::Unused))
}

#[test]
fn wave64_first_active_compare_elects_the_first_console_lane() {
    let f = func(&WAVE64_FIRST_ACTIVE);
    let st = structure(&f).unwrap();
    assert_eq!(first_active_counts(&st), (1, 1));
    validate(&translate(&f, &st).unwrap().words);
    assert!(crate::shader::io::refuse_wave(&f, &st, 64, false).is_ok());
    let exchange = crate::shader::io::refuse_wave(&f, &st, 32, false).unwrap();
    let at = *st
        .masks
        .lanes
        .iter()
        .find(|(_, u)| **u == LaneUse::FirstActive)
        .unwrap()
        .0;
    assert!(exchange.contains(&at));
    let mut st32 = st.clone();
    st32.exchange.extend(exchange);
    // first running lane: low half, upper half only, none at all
    for first in [4u32, 17, 31, 32, 40, 63, 64] {
        let input = |l: u32| vec![(Reg::V(0), if l % 64 >= first { 100 } else { 0 })];
        for (host, st) in [(64, &st), (32, &st32)] {
            let out = lock(&f, st, 128, host, input);
            for (l, o) in out.iter().enumerate() {
                let want = u32::from(l as u32 % 64 == first.max(4) && first < 64);
                assert_eq!(
                    get(o, Reg::V(3)),
                    want,
                    "first {first}, host {host}, lane {l}"
                );
            }
        }
    }
    // the cooperative form builds and validates
    let (f, _, s) = cooperative_program(&WAVE64_FIRST_ACTIVE);
    for lanes in [64, 128, 256] {
        validate(&translate_wave(&f, &s, lanes).unwrap().words);
    }
}

#[test]
fn wave64_first_active_compare_refuses_other_shapes() {
    let swap = |from: &str, to: &str| -> Vec<String> {
        WAVE64_FIRST_ACTIVE
            .iter()
            .map(|l| l.replace(from, to))
            .collect()
    };
    let none = |lines: Vec<String>| {
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let f = func(&lines);
        let uses = structure(&f).map_or((0, 0), |st| first_active_counts(&st));
        assert_eq!(uses, (0, 0), "{lines:?}");
    };
    // the first set bit of VCC, not of EXEC
    none(swap("s_ff1_i32_b64 s4, exec", "s_ff1_i32_b64 s4, vcc"));
    // the console index needs both counts
    none(
        swap("v_mbcnt_hi_u32_b32 v1, -1, v1", "v_mov_b32 v1, v1")
            .into_iter()
            .collect(),
    );
    none(swap(
        "v_mbcnt_hi_u32_b32 v1, -1, v1",
        "v_mbcnt_hi_u32_b32 v1, -1, 0",
    ));
    // halves swapped
    let mut halved: Vec<String> = WAVE64_FIRST_ACTIVE.iter().map(|l| l.to_string()).collect();
    halved[3] = "[w64] s_ff1_i32_b64 s4, exec".into();
    halved.insert(3, "s_mov_b32 s8, exec_hi".into());
    halved.insert(4, "s_mov_b32 s9, exec_lo".into());
    halved[5] = "[w64] s_ff1_i32_b64 s4, s[8:9]".into();
    none(halved);
    // the index read elsewhere
    let mut more: Vec<String> = WAVE64_FIRST_ACTIVE.iter().map(|l| l.to_string()).collect();
    more.push("v_mov_b32 v4, s4".into());
    none(more);
}

/// "Read the value of the first lane that is left" as a compiler writes it next to console
/// lane indices: the first set bit of the saved entry EXEC and EXEC picks the `v_readlane`.
const WAVE32_FIRST_SET_READ: [&str; 11] = [
    "s_mov_b32 s25, exec_lo",
    "v_mov_b32 v3, 0",
    "v_cmp_lt_u32 vcc_lo, 3, v0",
    "s_and_saveexec_b32 s2, vcc_lo",
    "s_cbranch_execz 7",
    "v_mbcnt_lo_u32_b32 v1, -1, 0",
    "s_and_b32 s0, s25, exec_lo",
    "s_ff1_i32_b32 s0, s0",
    "v_readlane_b32 s7, v0, s0",
    "v_mov_b32 v3, s7",
    "s_mov_b32 exec_lo, s2",
];

const WAVE64_FIRST_SET_READ: [&str; 12] = [
    "[w64] s_mov_b64 s[88:89], exec",
    "v_mov_b32 v3, 0",
    "[w64] v_cmp_lt_u32 vcc, 3, v0",
    "[w64] s_and_saveexec_b64 s[2:3], vcc",
    "s_cbranch_execz 9",
    "v_mbcnt_lo_u32_b32 v1, -1, 0",
    "v_mbcnt_hi_u32_b32 v1, -1, v1",
    "[w64] s_and_b64 s[4:5], s[88:89], exec",
    "[w64] s_ff1_i32_b64 s6, s[4:5]",
    "v_readlane_b32 s7, v0, s6",
    "v_mov_b32 v3, s7",
    "[w64] s_mov_b64 exec, s[2:3]",
];

/// The wave-aggregated atomic a compiler writes: the first remaining lane, found by comparing
/// the first set bit of the entry EXEC and EXEC with the console index, counts the lanes; every
/// lane reads that count and adds its rank.
const WAVE32_AGGREGATE: [&str; 20] = [
    "s_mov_b32 s25, exec_lo",
    "v_mov_b32 v35, 0",
    "v_mov_b32 v37, 0",
    "v_cmp_lt_u32 vcc_lo, 3, v0",
    "s_and_saveexec_b32 s20, vcc_lo",
    "s_cbranch_execz 21",
    "v_mbcnt_lo_u32_b32 v40, -1, 0",
    "s_and_b32 s16, s25, exec_lo",
    "s_and_b32 s17, s25, exec_lo",
    "s_ff1_i32_b32 s16, s16",
    "s_and_b32 s31, exec_lo, s17",
    "s_mov_b32 s29, exec_lo",
    "v_cmpx_eq_i32 s16, v40",
    "s_cbranch_execz 2",
    "s_bcnt1_i32_b32 s31, s31",
    "v_mov_b32 v35, s31",
    "s_mov_b32 exec_lo, s29",
    "s_and_b32 s16, s25, exec_lo",
    "s_and_b32 s17, s25, exec_lo",
    "s_ff1_i32_b32 s16, s16",
];

fn wave32_aggregate() -> Vec<&'static str> {
    let mut lines = WAVE32_AGGREGATE.to_vec();
    lines.extend([
        "s_and_b32 s17, exec_lo, s17",
        "v_readlane_b32 s16, v35, s16",
        "v_mbcnt_lo_u32_b32 v35, s17, 0",
        "v_add_nc_u32 v37, s16, v35",
        "s_mov_b32 exec_lo, s20",
    ]);
    lines
}

fn uses_of(st: &Structured, want: LaneUse) -> usize {
    st.masks.lanes.values().filter(|u| **u == want).count()
}

#[test]
fn first_set_reads_next_to_console_lane_indices_elect_by_console_lane() {
    let (f, st) = wave_ok(&WAVE32_FIRST_SET_READ);
    assert_eq!(uses_of(&st, LaneUse::FirstSet), 1);
    assert_eq!(uses_of(&st, LaneUse::ReadHostLane), 1);
    let p = translate(&f, &st).unwrap();
    validate(&p.words);
    // no host lane number is formed: the election and the read compare console indices
    assert!(stage::count_op(&p.words, spirv::Op::GroupNonUniformShuffle as u32) == 0);
    assert!(stage::count_op(&p.words, spirv::Op::GroupNonUniformBallotFindLSB as u32) == 0);
    assert!(crate::shader::io::refuse_wave(&f, &st, 32, false).is_ok());
    assert!(crate::shader::io::refuse_wave(&f, &st, 64, false).is_err());

    // wave64: a wave on 64 elects the same way; two halves of 32 need the whole workgroup
    let (f, st) = wave_ok(&WAVE64_FIRST_SET_READ);
    validate(&translate(&f, &st).unwrap().words);
    assert!(crate::shader::io::refuse_wave(&f, &st, 64, false).is_ok());
    assert!(crate::shader::io::refuse_wave(&f, &st, 32, false).is_err());
    let (f, _, s) = cooperative_program(&WAVE64_FIRST_SET_READ);
    assert!(crate::shader::structure::cooperative_masks_proved(&f, &s));
    for lanes in [64, 128] {
        validate(&translate_wave(&f, &s, lanes).unwrap().words);
    }
}

#[test]
fn wave32_aggregate_by_the_first_remaining_lane_on_a_device() {
    let lines = wave32_aggregate();
    let (f, st) = wave_ok(&lines);
    assert_eq!(uses_of(&st, LaneUse::ExecFirst), 1);
    assert_eq!(uses_of(&st, LaneUse::EarlyCount), 1);
    let p = translate(&f, &st).unwrap();
    validate(&p.words);
    assert_eq!(uses_of(&st, LaneUse::ExecMbcnt { half: 0 }), 1);
    assert!(crate::shader::io::refuse_wave(&f, &st, 32, false).is_ok());
    if !super::gpu::enabled() {
        return;
    }
    let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = Gpu::new().unwrap();
    let p = translate_wave(&f, &st, 32).unwrap();
    validate(&p.words);
    let width = p.outputs.len();
    let run = gpu.load(&p.words, p.inputs.len() * 32, width * 32).unwrap();
    for first in [0u32, 4, 17, 31, 32] {
        let v0 = |l: u32| if l >= first { 100 + l } else { l % 8 };
        let mut ins = Vec::new();
        for lane in 0..32 {
            ins.extend(p.inputs.iter().map(|r| if *r == V0 { v0(lane) } else { 0 }));
        }
        let got = run.go(&ins).unwrap();
        let k = p.outputs.iter().position(|k| k.0 == Reg::V(37)).unwrap();
        let active: Vec<u32> = (0..32).filter(|&l| v0(l) > 3).collect();
        for lane in 0..32u32 {
            let want = active
                .iter()
                .position(|&l| l == lane)
                .map_or(0, |rank| (active.len() + rank) as u32);
            assert_eq!(
                got[lane as usize * width + k],
                want,
                "first {first}, lane {lane}"
            );
        }
    }
}

#[test]
fn wave32_first_set_reads_elect_the_first_console_lane_on_a_device() {
    if !super::gpu::enabled() {
        return;
    }
    let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = Gpu::new().unwrap();
    let (f, st) = wave_ok(&WAVE32_FIRST_SET_READ);
    let p = translate_wave(&f, &st, 32).unwrap();
    validate(&p.words);
    let width = p.outputs.len();
    let run = gpu.load(&p.words, p.inputs.len() * 32, width * 32).unwrap();
    for first in [0u32, 4, 17, 31, 32] {
        let v0 = |l: u32| if l >= first { 100 + l } else { l % 4 };
        let mut ins = Vec::new();
        for lane in 0..32 {
            ins.extend(p.inputs.iter().map(|r| if *r == V0 { v0(lane) } else { 0 }));
        }
        let got = run.go(&ins).unwrap();
        let k = p.outputs.iter().position(|k| k.0 == Reg::V(3)).unwrap();
        for lane in 0..32u32 {
            let active = v0(lane) > 3;
            let want = if active {
                v0((0..32).find(|&l| v0(l) > 3).unwrap())
            } else {
                0
            };
            assert_eq!(
                got[lane as usize * width + k],
                want,
                "first {first}, lane {lane}"
            );
        }
    }
}

#[test]
fn cooperative_wave64_has_uniform_scalar_flow_and_bounded_console_storage() {
    let lines = [
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "[w64] s_and_saveexec_b64 s[2:3], vcc",
        "s_cbranch_execz 2",
        "[w64] v_readfirstlane_b32 s5, v0",
        "v_mov_b32_e32 v1, s5",
        "[w64] s_mov_b64 exec, s[2:3]",
    ];
    let (f, _, s) = cooperative_program(&lines);
    assert!(s
        .branches
        .iter()
        .flatten()
        .all(|b| !matches!(b, BranchKind::Lane(_))));
    assert!(s.guards.iter().flatten().any(|g| *g == Guard::Active));
    for lanes in [1, 25, 32, 36, 64, 96, 128, 256, 1024] {
        let p = translate_wave(&f, &s, lanes).unwrap();
        validate(&p.words);
        // No physical subgroup lane layout is used by this lowering.
        let mut words = &p.words[5..];
        let mut constants = HashMap::new();
        let mut arrays = HashMap::new();
        let mut pointers = HashMap::new();
        let mut shared = 0;
        while !words.is_empty() {
            let op = words[0] & 0xffff;
            assert!(!(333..=366).contains(&op));
            match op {
                43 => {
                    constants.insert(words[2], words[3]);
                }
                28 => {
                    arrays.insert(words[1], constants[&words[3]]);
                }
                32 if words[2] == 4 => {
                    pointers.insert(words[1], words[3]);
                }
                59 if words[3] == 4 => {
                    shared += arrays[&pointers[&words[1]]];
                }
                _ => {}
            }
            words = &words[(words[0] >> 16) as usize..];
        }
        assert_eq!(shared, lanes + 2); // 4 * lanes + 8 bytes, reused after retirement.
    }
}

#[test]
fn cooperative_wave64_operations_match_console_waves_on_a_device() {
    if !super::gpu::enabled() {
        return;
    }
    let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = Gpu::new().unwrap();
    let programs = [
        vec![
            "[w64] v_cmp_lt_u32 vcc, 31, v0",
            "[w64] s_and_saveexec_b64 s[2:3], vcc",
            "s_cbranch_execz 2",
            "[w64] v_readfirstlane_b32 s5, v0",
            "v_mov_b32_e32 v1, s5",
            "[w64] s_mov_b64 exec, s[2:3]",
            "[w64] v_readfirstlane_b32 s6, v0",
        ],
        vec![
            "[w64] v_cmp_lt_u32 vcc, 31, v0",
            "[w64] s_bcnt1_i32_b64 s4, vcc",
            "[w64] s_ff1_i32_b64 s5, vcc",
            "[w64] v_readlane_b32 s6, v0, s5",
            "[w64] v_readlane_b32 s7, v0, 0",
            "[w64] v_readlane_b32 s8, v0, 31",
            "[w64] v_readlane_b32 s9, v0, 32",
            "[w64] v_readlane_b32 s10, v0, 63",
        ],
        vec![
            "[w64] v_cmp_lt_u32 vcc, 31, v0",
            "[w64] s_and_saveexec_b64 s[2:3], vcc",
            "s_cselect_b32 s7, 1, 0",
            "[w64] s_mov_b64 exec, s[2:3]",
            "v_mov_b32_e32 v1, s7",
        ],
        LOOP_FIRST.to_vec(),
        voted_loop(),
        voted("s_cbranch_vccz 1"),
        voted("s_cbranch_vccnz 1"),
        vec![
            "ds_swizzle_b32 v1, v0 offset:swizzle(QUAD_PERM,1,0,3,2)",
            "v_mov_b32_dpp v2, v1 row_shr:1 row_mask:0xf bank_mask:0xf bound_ctrl:1",
        ],
        vec![
            "[w64] v_cmp_lt_u32 vcc, 31, v0",
            "[w64] s_ff1_i32_b64 s5, vcc",
            "v_mov_b32_e32 v2, s5",
        ],
        WAVE64_FIRST_ACTIVE.to_vec(),
        WAVE64_FIRST_SET_READ.to_vec(),
        vec![
            "[w64] v_cmp_lt_u32 vcc, 31, v0",
            "s_cmp_eq_u64 vcc, 0",
            "s_cselect_b32 s7, 1, 0",
            "s_cmp_eq_u64 vcc, exec",
            "s_cselect_b32 s6, 1, 0",
        ],
        wave_or_read_from_last_lane(),
        cooperative_sum_section(),
    ];
    for (number, lines) in programs.iter().enumerate() {
        let (f, reference, s) = cooperative_program(lines);
        let operations: &[WaveOp] = if number + 1 == programs.len() {
            &[
                WaveOp::IAdd,
                WaveOp::UMin,
                WaveOp::UMax,
                WaveOp::SMin,
                WaveOp::SMax,
                WaveOp::And,
                WaveOp::Or,
                WaveOp::Xor,
            ]
        } else {
            &[WaveOp::IAdd]
        };
        for &operation in operations {
            let (mut reference, mut s) = (reference.clone(), s.clone());
            if number + 1 == programs.len() {
                for use_ in reference
                    .masks
                    .lanes
                    .values_mut()
                    .chain(s.masks.lanes.values_mut())
                {
                    if let LaneUse::WaveOut { op, .. } = use_ {
                        *op = operation;
                    }
                }
            }
            for lanes in [64, 128] {
                let p = translate_wave(&f, &s, lanes).unwrap();
                validate(&p.words);
                let width = p.outputs.len();
                let run = gpu
                    .load(
                        &p.words,
                        p.inputs.len() * lanes as usize,
                        width * lanes as usize,
                    )
                    .unwrap();
                for first in [0, 17, 31, 32, 63, 64] {
                    // Wave 0 has a possibly empty upper-only EXEC; wave 1 differs from it.
                    let input = |l: u32| {
                        if number + 1 == programs.len() {
                            return vec![(
                                V0,
                                [0, 1, u32::MAX, 0x8000_0000, 0x7fff_ffff, 7, 0x8000_0001]
                                    [l as usize % 7],
                            )];
                        }
                        vec![(
                            V0,
                            if l < 64 {
                                if l >= first {
                                    100 + l
                                } else {
                                    l % 4
                                }
                            } else {
                                128 + l
                            },
                        )]
                    };
                    let mut ins = Vec::new();
                    for lane in 0..lanes {
                        let values = input(lane);
                        ins.extend(
                            p.inputs.iter().map(|r| {
                                values.iter().find(|(k, _)| k == r).map_or(0, |(_, v)| *v)
                            }),
                        );
                    }
                    let got = run.go(&ins).unwrap();
                    for base in (0..lanes).step_by(64) {
                        let want = lock(&f, &reference, 64, 64, |l| input(base + l));
                        for (l, output) in want.iter().enumerate() {
                            for (k, key) in p.outputs.iter().enumerate() {
                                let Some(&expected) = output.get(key) else {
                                    continue;
                                };
                                // FirstSet is a host index in the old oracle; in wave64 it is
                                // the console index, except its empty-mask value is explicit.
                                assert_eq!(
                                    got[(base as usize + l) * width + k],
                                    expected,
                                    "program {number}, {lanes} lanes, first {first}, lane {}, {}",
                                    base as usize + l,
                                    key.0
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// `WaveActiveBitOr` as a compiler writes it for a wave64: the lanes of each row of 16 combine
/// by DPP, the two rows of each half by `v_permlanex16`, the halves by `v_readlane` of lane 0
/// into the upper one, and the program reads the result at lane 63 once EXEC is back.
fn wave_or_read_from_last_lane() -> Vec<&'static str> {
    vec![
        "[w64] s_or_saveexec_b64 s[4:5], -1",
        "[w64] v_cndmask_b32_e64 v1, 0, v0, s[4:5]",
        "v_or_b32_dpp v1, v1, v1 quad_perm:[1,0,3,2] row_mask:0xf bank_mask:0xf fi:1",
        "v_or_b32_dpp v1, v1, v1 quad_perm:[2,3,0,1] row_mask:0xf bank_mask:0xf fi:1",
        "v_or_b32_dpp v1, v1, v1 row_half_mirror row_mask:0xf bank_mask:0xf fi:1",
        "v_or_b32_dpp v1, v1, v1 row_mirror row_mask:0xf bank_mask:0xf fi:1",
        "v_permlanex16_b32 v2, v1, 0, 0",
        "v_or_b32_e32 v1, v1, v2",
        "[w64] v_readlane_b32 s6, v1, 0",
        "v_or_b32_e32 v1, s6, v1",
        "[w64] s_mov_b64 exec, s[4:5]",
        "[w64] v_readlane_b32 s7, v1, 63",
        "v_mov_b32_e32 v3, s7",
    ]
}

#[test]
fn cooperative_wave64_or_reduction_read_at_the_last_lane_is_proved() {
    let (f, _, s) = cooperative_program(&wave_or_read_from_last_lane());
    assert!(s.masks.lanes.values().any(|u| matches!(
        u,
        LaneUse::WaveOut {
            op: WaveOp::Or,
            scan: Scan::Reduce,
            ..
        }
    )));
    validate(&translate_wave(&f, &s, 128).unwrap().words);
}

#[test]
fn wave_or_reduction_read_at_a_lane_that_lacks_it_is_refused() {
    // lane 5 holds the OR of lanes 0..31 only
    let mut lines = wave_or_read_from_last_lane();
    lines[11] = "[w64] v_readlane_b32 s7, v1, 5";
    // the row forms inside are translated one by one now; the section is still refused at the
    // read of a lane the section did not handle
    assert!(
        !first_cross_lane(&lines).is_empty(),
        "{:?}",
        first_cross_lane(&lines)
    );
}

#[test]
fn wave64_loop_counter_moved_as_a_pair_is_not_a_mask() {
    // `s_mov_b64 s[2:3], s[0:1]` of a counter and the dword the loop carries back: the pair
    // reads itself, no mask starts the cycle, so s2 is a number
    let lines = [
        "s_mov_b32 s0, 0",
        "s_mov_b32 s1, 0",
        "[w64] s_mov_b64 s[2:3], s[0:1]",
        "s_lshl_b32 s4, s2, 3",
        "s_add_u32 s0, s2, 1",
        "s_mov_b32 s1, s3",
        "s_cmp_lt_u32 s0, 4",
        "s_cbranch_scc1 -6",
    ];
    assert_eq!(first_cross_lane(&lines), "");
}

#[test]
fn wave64_mask_dwords_move_one_at_a_time() {
    let mut lines = vec![
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "s_mov_b32 s4, vcc_lo",
        "s_mov_b32 s5, vcc_hi",
        "[w64] v_cndmask_b32_e64 v1, 0, v0, s[4:5]",
    ];
    assert_eq!(first_cross_lane(&lines), "");
    let (f, s) = wave_ok(&lines);
    validate(&translate_wave(&f, &s, 64).unwrap().words);
    // read as a number, a moved dword is still a mask the program uses as one
    lines.push("s_lshl_b32 s6, s4, 3");
    assert_ne!(first_cross_lane(&lines), "");
}

#[test]
fn wave64_mask_pair_proofs_share_phi_subgraphs() {
    let mut lines = vec![
        "[w64] v_cmp_lt_u32 s[4:5], 31, v0",
        "[w64] v_cmp_lt_u32 s[8:9], 7, v0",
    ];
    // Each join's two pairs refer to both pairs at the preceding join. Expanding
    // every incoming path independently makes this linear program exponential.
    for _ in 0..24 {
        lines.extend([
            "s_cmp_eq_u32 s0, 0",
            "s_cbranch_scc1 3",
            "[w64] s_mov_b64 s[10:11], s[4:5]",
            "[w64] s_mov_b64 s[4:5], s[8:9]",
            "[w64] s_mov_b64 s[8:9], s[10:11]",
        ]);
    }
    lines.push("[w64] v_cndmask_b32_e64 v1, 0, v0, s[4:5]");
    let (f, s) = wave_ok(&lines);
    validate(&translate_wave(&f, &s, 64).unwrap().words);
    // Reusing a successful subproof must not hide a later mismatched word.
    lines.insert(lines.len() - 1, "s_mov_b32 s5, 0");
    assert!(first_cross_lane(&lines).contains("incoherent wave64 mask pair"));
}

#[test]
fn wave64_spilled_mask_pairs_retain_the_original_word_provenance() {
    for swapped in [false, true] {
        let lines = [
            "[w64] v_cmp_lt_u32 vcc, 31, v0",
            if swapped {
                "s_mov_b32 s4, vcc_hi"
            } else {
                "s_mov_b32 s4, vcc_lo"
            },
            if swapped {
                "s_mov_b32 s5, vcc_lo"
            } else {
                "s_mov_b32 s5, vcc_hi"
            },
            "[w64] v_writelane_b32 v8, s4, 0",
            "[w64] v_writelane_b32 v8, s5, 1",
            "[w64] v_readlane_b32 s6, v8, 0",
            "[w64] v_readlane_b32 s7, v8, 1",
            "[w64] v_cndmask_b32_e64 v1, 0, v0, s[6:7]",
        ];
        let f = func(&lines);
        if swapped {
            assert!(structure(&f).is_err());
        } else {
            let s = structure(&f).unwrap();
            validate(&translate_wave(&f, &s, 64).unwrap().words);
        }
    }
}

#[test]
fn wave64_carry_masks_keep_their_order_after_a_vector_destination() {
    let lines = [
        "[w64] v_add_co_u32 v3, s[2:3], v0, v1",
        "[w64] v_cndmask_b32_e64 v1, 0, v0, s[2:3]",
    ];
    let (f, s) = wave_ok(&lines);
    validate(&translate_wave(&f, &s, 64).unwrap().words);
}

#[test]
fn wave64_full_mask_reads_require_matching_ordered_halves() {
    for copies in [
        vec!["s_mov_b32 s4, vcc_lo", "s_mov_b32 s5, 0"],
        vec!["s_mov_b32 s4, vcc_lo", "s_mov_b32 s5, s7"],
        vec!["s_mov_b32 s4, vcc_hi", "s_mov_b32 s5, vcc_lo"],
    ] {
        for consumer in [
            "[w64] v_cndmask_b32_e64 v1, 0, v0, s[4:5]",
            "[w64] s_and_b64 s[8:9], s[4:5], exec",
            "[w64] s_mov_b64 vcc, s[4:5]",
        ] {
            let mut lines = vec![
                "[w64] v_cmp_lt_u32 vcc, 31, v0",
                "[w64] v_cmp_lt_u32 s[6:7], 7, v0",
            ];
            lines.extend(&copies);
            lines.push(consumer);
            if consumer.contains("s_mov_b64 vcc") {
                lines.push("s_cbranch_vccnz 1");
                lines.push("v_mov_b32_e32 v1, v0");
            }
            assert!(
                first_cross_lane(&lines).contains("incoherent wave64 mask pair"),
                "{lines:?}"
            );
            assert!(structure(&func(&lines)).is_err());
        }
    }
    let asymmetric_scalar = [
        "s_mov_b32 s0, 0",
        "s_mov_b32 s1, -1",
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "[w64] s_and_b64 s[2:3], vcc, s[0:1]",
        "[w64] v_cndmask_b32_e64 v1, 0, v0, s[2:3]",
    ];
    assert!(first_cross_lane(&asymmetric_scalar).contains("incoherent wave64 mask pair"));
    assert!(structure(&func(&asymmetric_scalar)).is_err());
    let lines = [
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "[w64] v_cmp_lt_u32 s[6:7], 7, v0",
        "s_mov_b32 s4, s6",
        "s_mov_b32 vcc_lo, s4",
        "[w64] v_cndmask_b32_e32 v1, 0, v0, vcc",
    ];
    assert!(first_cross_lane(&lines).contains("incoherent wave64 mask pair"));
    assert!(structure(&func(&lines)).is_err());
    let mut branch = lines[..4].to_vec();
    branch.extend(["s_cbranch_vccnz 1", "v_mov_b32_e32 v1, v0"]);
    assert!(first_cross_lane(&branch).contains("incoherent wave64 mask pair"));
    assert!(structure(&func(&branch)).is_err());
}

#[test]
fn cooperative_scalar_exec_operations_preserve_untyped_dwords() {
    for operation in [
        "[w64] s_and_saveexec_b64 s[2:3], s[4:5]",
        "[w64] s_andn1_wrexec_b64 s[2:3], s[4:5]",
    ] {
        // SGPR inputs model a memory-loaded mask, outside the per-lane mask type.
        let lines = ["[w64] s_mov_b64 exec, s[6:7]", operation];
        let (f, _, s) = cooperative_program(&lines);
        assert!(f
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .flat_map(|i| &i.dsts)
            .filter(|(r, _)| matches!(r, Reg::S(2) | Reg::S(3)))
            .all(|(_, v)| !s.masks.is_mask(*v)));
        let p = translate_wave(&f, &s, 64).unwrap();
        validate(&p.words);
        // A scalar EXEC write must never extract bit zero to guard its SGPRs.
        let mut constants = HashMap::new();
        let mut words = &p.words[5..];
        while !words.is_empty() {
            match words[0] & 0xffff {
                43 => {
                    constants.insert(words[2], words[3]);
                }
                199 => {
                    assert_ne!(constants.get(&words[3]), Some(&1));
                    assert_ne!(constants.get(&words[4]), Some(&1));
                }
                _ => {}
            }
            words = &words[(words[0] >> 16) as usize..];
        }
        if !gpu::enabled() {
            continue;
        }
        let _lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let g = Gpu::new().unwrap();
        let input: Vec<u32> = (0..64)
            .flat_map(|_| {
                p.inputs.iter().map(|r| match r {
                    Reg::S(4) => 0x0f0f_0f0f,
                    Reg::S(5) => 0xff00_ff00,
                    Reg::S(6) => 0xff00_f00f,
                    Reg::S(7) => 0x1234_5678,
                    _ => 0,
                })
            })
            .collect();
        let out = g
            .load(&p.words, input.len(), p.outputs.len() * 64)
            .unwrap()
            .go(&input)
            .unwrap();
        for lane in out.chunks(p.outputs.len()) {
            for (k, (r, _)) in p.outputs.iter().enumerate() {
                let expected = match r {
                    Reg::S(2) if operation.contains("saveexec") => Some(0xff00_f00f),
                    Reg::S(3) if operation.contains("saveexec") => Some(0x1234_5678),
                    Reg::S(2) if operation.contains("wrexec") => Some(0xf000_f000),
                    Reg::S(3) if operation.contains("wrexec") => Some(0x0034_0078),
                    Reg::ExecLo if operation.contains("saveexec") => Some(0x0f00_000f),
                    Reg::ExecHi if operation.contains("saveexec") => Some(0x1200_5600),
                    Reg::ExecLo => Some(0xf000_f000),
                    Reg::ExecHi => Some(0x0034_0078),
                    _ => None,
                };
                if let Some(expected) = expected {
                    assert_eq!(lane[k], expected, "{operation}, {r:?}");
                }
            }
        }
    }
}

pub(super) fn cooperative_sum_section() -> Vec<&'static str> {
    vec![
        "[w64] s_or_saveexec_b64 s[4:5], -1",
        "v_mov_b32_e32 v1, v0",
        "v_mov_b32_dpp v2, v1 row_shr:1 row_mask:0xf bank_mask:0xf bound_ctrl:1",
        "v_add_nc_u32_e32 v1, v1, v2",
        "v_mov_b32_dpp v2, v1 row_shr:2 row_mask:0xf bank_mask:0xf bound_ctrl:1",
        "v_add_nc_u32_e32 v1, v1, v2",
        "v_mov_b32_dpp v2, v1 row_shr:4 row_mask:0xf bank_mask:0xf bound_ctrl:1",
        "v_add_nc_u32_e32 v1, v1, v2",
        "v_mov_b32_dpp v2, v1 row_shr:8 row_mask:0xf bank_mask:0xf bound_ctrl:1",
        "v_add_nc_u32_e32 v1, v1, v2",
        "v_permlanex16_b32 v2, v1, -1, -1",
        "s_mov_b32 exec_lo, 0xffff0000",
        "s_mov_b32 exec_hi, 0xffff0000",
        "v_add_nc_u32_e32 v1, v1, v2",
        "[w64] s_mov_b64 exec, -1",
        "[w64] v_readlane_b32 s6, v1, 31",
        "[w64] v_readlane_b32 s7, v1, 63",
        "v_mov_b32_e32 v3, s6",
        "v_add_nc_u32_e32 v3, s7, v3",
        "s_mov_b32 exec_lo, 0",
        "s_mov_b32 exec_hi, -1",
        "v_add_nc_u32_e32 v1, s6, v1",
        "[w64] s_mov_b64 exec, s[4:5]",
        "v_mov_b32_e32 v4, v1",
        "v_mov_b32_e32 v5, v3",
    ]
}

#[test]
fn cooperative_wave64_reductions_and_scans_are_proved_from_isa_sections() {
    let (f, _, s) = cooperative_program(&cooperative_sum_section());
    assert!(s.masks.lanes.values().any(|u| matches!(
        u,
        LaneUse::WaveOut {
            op: WaveOp::IAdd,
            scan: Scan::Reduce,
            ..
        }
    )));
    assert!(s.masks.lanes.values().any(|u| matches!(
        u,
        LaneUse::WaveOut {
            op: WaveOp::IAdd,
            scan: Scan::Inclusive,
            ..
        }
    )));
    validate(&translate_wave(&f, &s, 128).unwrap().words);
}

/// `WavePrefixSum` as the compiler writes it for a wave64: an inclusive sum within each row of
/// 16 by DPP row shifts (the old value kept where no source lane exists), row 15's total moved
/// to the next row by `v_permlanex16` with FI under EXEC 0xffff0000 (its source lanes are
/// inactive), the lower half's total added to the upper one, minus the lane's own value.
pub(super) const WAVE64_PREFIX_SUM: [&str; 18] = [
    "[w64] s_or_saveexec_b64 s[4:5], -1",
    "[w64] v_cndmask_b32_e64 v1, 0, v0, s[4:5]",
    "v_mov_b32_e32 v2, v1",
    "v_add_nc_u32_dpp v2, v2, v2 row_shr:1 row_mask:0xf bank_mask:0xf bound_ctrl:1",
    "v_add_nc_u32_dpp v2, v2, v2 row_shr:2 row_mask:0xf bank_mask:0xf",
    "v_add_nc_u32_dpp v2, v2, v2 row_shr:4 row_mask:0xf bank_mask:0xf",
    "v_add_nc_u32_dpp v2, v2, v2 row_shr:8 row_mask:0xf bank_mask:0xf",
    "s_mov_b32 exec_lo, 0xffff0000",
    "s_mov_b32 exec_hi, 0xffff0000",
    "v_permlanex16_b32 v3, v2, -1, -1 op_sel:[1,0]",
    "v_add_nc_u32_e32 v2, v3, v2",
    "[w64] v_readlane_b32 s9, v2, 31",
    "s_mov_b32 exec_lo, 0",
    "s_mov_b32 exec_hi, -1",
    "v_add_nc_u32_e32 v2, s9, v2",
    "s_mov_b32 exec_lo, -1",
    "v_sub_nc_u32_e32 v2, v2, v1",
    "[w64] s_mov_b64 exec, s[4:5]",
];

/// The same prefix sum of a uniform value, as the console compiler writes it: the SGPR is moved
/// to a VGPR before the section, EXEC is restored to all ones before the closing subtraction,
/// and the section's result is copied out after the restore.
const WAVE64_UNIFORM_PREFIX_SUM: [&str; 24] = [
    "v_mov_b32_e32 v4, s3",
    "[w64] s_or_saveexec_b64 s[4:5], -1",
    "[w64] v_cndmask_b32_e64 v1, 0, v4, s[4:5]",
    "v_mov_b32_e32 v2, v1",
    "v_add_nc_u32_dpp v2, v2, v2 row_shr:1 row_mask:0xf bank_mask:0xf bound_ctrl:1",
    "v_add_nc_u32_dpp v2, v2, v2 row_shr:2 row_mask:0xf bank_mask:0xf",
    "v_add_nc_u32_dpp v2, v2, v2 row_shr:4 row_mask:0xf bank_mask:0xf",
    "v_add_nc_u32_dpp v2, v2, v2 row_shr:8 row_mask:0xf bank_mask:0xf",
    "s_mov_b32 exec_lo, 0xffff0000",
    "s_mov_b32 exec_hi, 0xffff0000",
    "v_permlanex16_b32 v3, v2, -1, -1 op_sel:[1,0]",
    "v_add_nc_u32_e32 v2, v3, v2",
    "[w64] v_readlane_b32 s9, v2, 31",
    "s_mov_b32 exec_lo, 0",
    "s_mov_b32 exec_hi, -1",
    "v_add_nc_u32_e32 v2, s9, v2",
    "s_mov_b32 exec_lo, -1",
    "s_mov_b32 exec_hi, -1",
    "v_sub_nc_u32_e32 v2, v2, v1",
    "[w64] s_mov_b64 exec, s[4:5]",
    "v_mov_b32_e32 v4, s10",
    "v_mov_b32_e32 v6, s11",
    "v_mov_b32_e32 v5, v2",
    "v_add_nc_u32_e32 v5, s7, v5",
];

#[test]
fn wave64_prefix_sum_of_a_uniform_value_is_proved() {
    let (f, reference, s) = cooperative_program(&WAVE64_UNIFORM_PREFIX_SUM);
    assert!(s.masks.lanes.values().any(|u| matches!(
        u,
        LaneUse::WaveOut {
            op: WaveOp::IAdd,
            scan: Scan::Exclusive,
            ..
        }
    )));
    let out = lock(&f, &reference, 64, 64, |_| {
        vec![(Reg::S(3), 7), (Reg::S(7), 100)]
    });
    for (l, o) in out.iter().enumerate() {
        assert_eq!(get(o, Reg::V(5)), 100 + 7 * l as u32, "lane {l}");
    }
    for lanes in [64, 128] {
        validate(&translate_wave(&f, &s, lanes).unwrap().words);
    }
}

/// The same prefix sum inside a loop: the partially written `v3` of one iteration reaches the
/// next one through a phi, which reads it only as the old value of the lanes `v_permlanex16`
/// leaves out.
#[test]
fn wave64_prefix_sum_in_a_loop_carries_the_partial_temporary() {
    // the loop starts after the entry instruction (no program branches back to its entry)
    let mut lines = vec!["s_mov_b32 s13, 0"];
    lines.extend(&WAVE64_UNIFORM_PREFIX_SUM[..19]);
    lines.extend([
        "[w64] s_mov_b64 exec, s[4:5]",
        "v_mov_b32_e32 v5, v2",
        "s_sub_i32 s12, s12, 1",
        "s_cmp_lg_u32 s12, 0",
        "s_cbranch_scc1 -33",
    ]);
    let (f, reference, s) = cooperative_program(&lines);
    assert!(s.masks.lanes.values().any(|u| matches!(
        u,
        LaneUse::WaveOut {
            op: WaveOp::IAdd,
            scan: Scan::Exclusive,
            ..
        }
    )));
    let out = lock(&f, &reference, 64, 64, |_| {
        vec![(Reg::S(3), 7), (Reg::S(12), 3)]
    });
    for (l, o) in out.iter().enumerate() {
        assert_eq!(get(o, Reg::V(5)), 7 * l as u32, "lane {l}");
    }
    validate(&translate_wave(&f, &s, 64).unwrap().words);
}

#[test]
fn wave64_prefix_sum_reads_inactive_lanes_through_permlanex16_fi() {
    let mut lines = WAVE64_PREFIX_SUM.to_vec();
    lines.push("v_mov_b32_e32 v4, v2");
    let (f, reference, s) = cooperative_program(&lines);
    assert!(s.masks.lanes.values().any(|u| matches!(
        u,
        LaneUse::WaveOut {
            op: WaveOp::IAdd,
            scan: Scan::Exclusive,
            ..
        }
    )));
    let input = |l: u32| 3 * l + 1;
    let out = lock(&f, &reference, 64, 64, |l| vec![(V0, input(l))]);
    for (l, o) in out.iter().enumerate() {
        let want: u32 = (0..l as u32).map(input).sum();
        assert_eq!(get(o, Reg::V(4)), want, "lane {l}");
    }
    for lanes in [64, 128] {
        validate(&translate_wave(&f, &s, lanes).unwrap().words);
    }
    // without FI the moved totals come from lanes EXEC leaves out: no section is proved
    let mut plain = lines.clone();
    plain[9] = "v_permlanex16_b32 v3, v2, -1, -1";
    let f = func(&plain);
    let proved = structure(&f).is_ok_and(|st| {
        st.masks
            .lanes
            .values()
            .any(|u| matches!(u, LaneUse::WaveOut { .. }))
    });
    assert!(!proved);
}

#[test]
fn cooperative_wave64_requires_canonical_mask_words() {
    // a count of one word keeps the console half it came from
    let f = func(&[
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "s_bcnt1_i32_b32 s4, vcc_hi",
    ]);
    let s = structure(&f).unwrap();
    assert!(crate::shader::structure::cooperative_masks_proved(&f, &s));
    // swapped words are not a console-ordered 64-bit mask
    let f = func(&[
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "s_mov_b32 s4, vcc_hi",
        "s_mov_b32 s5, vcc_lo",
        "[w64] s_bcnt1_i32_b64 s6, s[4:5]",
    ]);
    match structure(&f) {
        Ok(s) => assert!(!crate::shader::structure::cooperative_masks_proved(&f, &s)),
        Err(e) => assert!(matches!(
            e,
            crate::shader::structure::StructError::CrossLane(_)
        )),
    }
}

/// A wave64 compute kernel that widens its entry EXEC to whole quads, narrows it twice and
/// counts a mask built from the saved copies.
pub(super) fn wqm_masked_count(wqm_source: &'static str) -> Vec<&'static str> {
    vec![
        "[w64] s_mov_b64 s[56:57], exec",
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        wqm_source,
        "[w64] v_cmp_gt_u32 s[20:21], 100, v0",
        "[w64] s_and_saveexec_b64 s[6:7], s[20:21]",
        "[w64] s_mov_b64 exec, s[6:7]",
        "[w64] s_and_b64 s[0:1], s[20:21], exec",
        "[w64] s_and_b64 s[2:3], s[56:57], exec",
        "[w64] s_and_b64 s[0:1], s[0:1], s[2:3]",
        "[w64] s_xor_b64 s[0:1], s[0:1], s[2:3]",
        "[w64] s_bcnt1_i32_b64 s4, s[0:1]",
    ]
}

#[test]
fn cooperative_wave64_masks_keep_their_halves_through_a_wqm_of_the_entry_exec() {
    let (f, _, s) = cooperative_program(&wqm_masked_count("[w64] s_wqm_b64 exec, exec"));
    assert!(crate::shader::structure::cooperative_masks_proved(&f, &s));
    for lanes in [64, 128] {
        validate(&translate_wave(&f, &s, lanes).unwrap().words);
    }
}

#[test]
fn cooperative_wave64_refuses_a_wqm_of_a_narrowed_mask() {
    // the emitter copies `s_wqm` lane by lane: a quad member the source leaves out would
    // stay out of the count
    let f = func(&wqm_masked_count("[w64] s_wqm_b64 exec, vcc"));
    if let Ok(s) = structure(&f) {
        assert!(!crate::shader::structure::cooperative_masks_proved(&f, &s));
    }
}
