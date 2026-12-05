use super::*;

/// The size in dwords of the instructions `lines` assemble to.
fn dwords(lines: &[&str]) -> usize {
    lines
        .iter()
        .map(|l| super::super::encoding(l).len() / 4)
        .sum()
}

/// A wave64 program of 256 lanes (four console waves) whose lanes below 100 run a region that
/// meets at a barrier: wave 0 enters whole, wave 1 in part, waves 2 and 3 skip to the end.
/// Every lane first zeroes its LDS slot. In the region a lane writes `v2 + lane` there, waits,
/// and stores what the lane of the other half of its wave wrote. `if_else` picks `v2` in a
/// scalar branch whose taken side narrows EXEC and restores it, so EXEC is a phi at the join,
/// then narrows that in a loop.
fn half_wave_region(if_else: bool) -> ParsedShader {
    let mut lines = CS_BUFFER.to_vec();
    lines.extend([
        "v_lshlrev_b32 v1, 2, v0",
        "v_mov_b32 v5, 0",
        "ds_write_b32 v1, v5",
        "s_waitcnt lgkmcnt(0)",
        "s_barrier",
        "[w64] v_cmp_gt_u32 vcc, 100, v0",
        "[w64] s_and_saveexec_b64 s[10:11], vcc",
    ]);
    let mut body = vec!["v_mov_b32 v2, 0x3e8"];
    if if_else {
        let taken = [
            "[w64] s_mov_b64 s[6:7], exec",
            "[w64] v_cmpx_gt_u32 32, v0",
            "v_mov_b32 v2, 0x7d0",
            "[w64] s_mov_b64 exec, s[6:7]",
        ];
        body.extend(["s_cmp_eq_u32 s2, 0", "s_cbranch_scc1 5"]);
        assert_eq!(dwords(&taken), 5);
        body.extend(taken);
        // a scalar loop that narrows the joined EXEC again, thrice, and restores it
        let looped = [
            "[w64] s_mov_b64 s[6:7], exec",
            "[w64] v_cmpx_gt_u32 32, v0",
            "v_add_nc_u32 v2, v2, v0",
            "[w64] s_mov_b64 exec, s[6:7]",
            "s_add_i32 s5, s5, 1",
            "s_cmp_eq_u32 s5, 3",
        ];
        assert_eq!(dwords(&looped), 6);
        body.push("s_mov_b32 s5, 0");
        body.extend(looped);
        body.push("s_cbranch_scc0 -7");
    }
    body.extend([
        "v_add_nc_u32 v2, v2, v0",
        "ds_write_b32 v1, v2",
        "s_waitcnt lgkmcnt(0)",
        "s_barrier",
        "v_xor_b32 v3, 32, v0",
        "v_lshlrev_b32 v3, 2, v3",
        "ds_read_b32 v4, v3",
        "s_waitcnt lgkmcnt(0)",
        "buffer_store_dword v4, v1, s[12:15], 0 offen",
    ]);
    let skip = match dwords(&body) {
        14 => "s_cbranch_execz 14",
        29 => "s_cbranch_execz 29",
        n => panic!("a region of {n} dwords"),
    };
    lines.push(skip);
    lines.extend(body);
    let mut c = CsSpec::new(4 << 1, [256, 1, 1]);
    c.lds = 1024;
    cs_blob(&lines, &c)
}

fn run_half_wave_region(if_else: bool, s2: u32) {
    for sg in [32, 64] {
        let p = half_wave_region(if_else);
        let t = io::translate_stage(&p, &[], None, sg).unwrap_or_else(|e| panic!("{sg}: {e}"));
        validate(&t.words);
        // every invocation enters: no subgroup vote, only the program's own barriers
        assert_eq!(
            insts(&t.words).iter().filter(|(op, _)| *op == 224).count(),
            2
        );
        assert_eq!(count_op(&t.words, 335), 0);
        let Some(g) = device() else { continue };
        let _lock = super::GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (out, _) = g
            .run_stage(&t.words, [1, 1, 1], &[(2, s2)], &[], &[], 256)
            .unwrap();
        let wrote = |lane: u32| {
            let v2 = if if_else && s2 != 0 && lane < 32 {
                2000
            } else {
                1000
            };
            let thrice = if if_else && lane < 32 { 3 * lane } else { 0 };
            if lane < 100 {
                v2 + lane + thrice
            } else {
                0
            }
        };
        for (lane, v) in (0u32..).zip(out.iter()) {
            let want = if lane < 100 { wrote(lane ^ 32) } else { 0 };
            assert_eq!(*v, want, "s2 {s2}, subgroup {sg}, lane {lane}");
        }
    }
}

#[test]
fn a_wave64_region_with_a_barrier_is_entered_on_subgroups_of_32() {
    run_half_wave_region(false, 0);
}

#[test]
fn an_entered_region_keeps_its_exec_through_a_scalar_if() {
    for s2 in [0, 1] {
        run_half_wave_region(true, s2);
    }
}

/// The same 256 lanes: in the region, EXEC narrows to the lanes above 20 and the first of them
/// (`WaveIsFirstLane`: the first set bit of EXEC against the console lane index; lane 21 in
/// wave 0, lane 64 in wave 1) stores how many of its wave's active lanes are below 80
/// (`WaveActiveCountBits`): 43 over both halves of wave 0, 16 in wave 1.
fn elected_in_region() -> ParsedShader {
    let mut lines = CS_BUFFER.to_vec();
    lines.extend([
        "v_lshlrev_b32 v1, 2, v0",
        "v_mov_b32 v5, 0",
        "[w64] v_cmp_gt_u32 vcc, 100, v0",
        "[w64] s_and_saveexec_b64 s[10:11], vcc",
    ]);
    let body = [
        "s_barrier",
        "[w64] s_mov_b64 s[8:9], exec",
        "[w64] v_cmpx_lt_u32 20, v0",
        "[w64] v_cmp_gt_u32 s[2:3], 80, v0",
        "[w64] s_ff1_i32_b64 s4, exec",
        "v_mbcnt_lo_u32_b32 v2, -1, 0",
        "v_mbcnt_hi_u32_b32 v2, -1, v2",
        "[w64] v_cmpx_eq_i32 s4, v2",
        "[w64] s_bcnt1_i32_b64 s0, s[2:3]",
        "v_mov_b32 v5, s0",
        "[w64] s_mov_b64 exec, s[8:9]",
        "buffer_store_dword v5, v1, s[12:15], 0 offen",
    ];
    let skip = match dwords(&body) {
        17 => "s_cbranch_execz 17",
        n => panic!("a region of {n} dwords"),
    };
    lines.push(skip);
    lines.extend(body);
    cs_blob(&lines, &CsSpec::new(4 << 1, [256, 1, 1]))
}

#[test]
fn an_entered_region_elects_the_first_active_lane_of_each_console_wave() {
    for sg in [32, 64] {
        let p = elected_in_region();
        let t = io::translate_stage(&p, &[], None, sg).unwrap_or_else(|e| panic!("{sg}: {e}"));
        validate(&t.words);
        assert_eq!(count_op(&t.words, 335), 0);
        let Some(g) = device() else { continue };
        // a module for subgroups of 64 elects within the host subgroup
        if sg != 32 {
            continue;
        }
        let _lock = super::GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (out, _) = g
            .run_stage(&t.words, [1, 1, 1], &[], &[], &[], 256)
            .unwrap();
        for (lane, v) in out.iter().enumerate() {
            let want = match lane {
                21 => 43,
                64 => 16,
                _ => 0,
            };
            assert_eq!(*v, want, "lane {lane}");
        }
    }
}

#[test]
fn an_election_stays_refused_on_a_subgroup_wider_than_the_wave() {
    // two console waves in one subgroup: the lowest lane index would be elected over both
    let e = io::translate_stage(&elected_in_region(), &[], None, 128).unwrap_err();
    assert!(format!("{e}").contains("the first active lane"), "{e}");
}
