use super::*;

/// The visibility-classifier pattern in a wave64 compute stage run on a 32-lane host
/// subgroup: a ballot (`v_cmp_lt_u32 vcc, 31, v0` with v0 the lane index: lanes 32..63
/// set), its popcount added to a counter by one `buffer_atomic_add` whose value is the
/// popcount in lane 0 and 0 elsewhere. The final counter must be the ballot's popcount
/// (32), read back by every one of the 64 lanes.
#[test]
fn wave64_ballot_feeds_one_atomic_add_per_wave() {
    let mut lines = CS_BUFFER.to_vec();
    lines.extend([
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "[w64] s_bcnt1_i32_b64 s4, vcc",
        "v_mov_b32_e32 v1, v0",
        "v_mov_b32_e32 v2, v1",
        "v_lshlrev_b32 v1, 2, v0",
        "buffer_store_dword v2, v1, s[12:15], 0 offen offset:256",
        "v_mov_b32_e32 v1, s4",
        "v_cmp_eq_u32 vcc, 0, v0",
        "v_cndmask_b32_e64 v2, 0, 1, vcc_lo",
        "v_mul_lo_u32 v2, v1, v2",
        "[w64] v_mov_b32_e32 v1, 0",
        "buffer_atomic_add v2, v1, s[12:15], 0 offen offset:16 glc",
        "[w64] s_waitcnt vmcnt(0)",
        "s_buffer_load_dword s5, s[12:15], 0x10",
        "s_waitcnt lgkmcnt(0)",
        "v_lshlrev_b32 v1, 2, v0",
        "v_mov_b32_e32 v4, s5",
        "buffer_store_dword v4, v1, s[12:15], 0 offen",
    ]);
    let p = cs_blob(&lines, &CsSpec::new(4 << 1, [64, 1, 1]));
    let t = io::translate_stage(&p, &[], None, 32).unwrap();
    validate(&t.words);
    let Some(g) = device() else { return };
    let _lock = super::GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (out, _) = g
        .run_stage(&t.words, [1, 1, 1], &[], &[], &[], 192)
        .unwrap();
    // every lane stores its id at dword 64 + lane, and the counter (dword 4, byte offset
    // 0x10) at dword `lane`: one atomic added the ballot popcount exactly once
    for lane in 0..64 {
        assert_eq!(out[64 + lane], lane as u32, "lane {lane}'s id");
        assert_eq!(out[lane], 32, "lane {lane}'s readback of the counter");
    }
}

/// Minimal repro of the v439 finding: in a wave64 stage on a 32-lane host subgroup, a
/// `v_cmpx_*` followed by `s_mov_b64 exec, -1` (EXEC restore) must re-enable both host
/// halves — every one of the 64 lanes stores its id afterwards.
#[test]
fn wave64_store_after_cmpx_and_exec_restore_lands_in_both_halves() {
    let mut lines = CS_BUFFER.to_vec();
    lines.extend([
        "[w64] v_cmpx_eq_u32 0, v0",
        "[w64] s_mov_b64 exec, -1",
        "v_lshlrev_b32 v1, 2, v0",
        "v_mov_b32 v4, v0",
        "buffer_store_dword v4, v1, s[12:15], 0 offen",
    ]);
    let p = cs_blob(&lines, &CsSpec::new(4 << 1, [64, 1, 1]));
    let t = io::translate_stage(&p, &[], None, 32).unwrap();
    validate(&t.words);
    let Some(g) = device() else { return };
    let _lock = super::GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (out, _) = g
        .run_stage(&t.words, [1, 1, 1], &[], &[], &[], 256)
        .unwrap();
    for (lane, v) in out.iter().enumerate().take(64) {
        assert_eq!(*v, lane as u32, "lane {lane}'s id store");
    }
}

/// Same pattern gated by `v_cmpx_eq_u32` (the atomic executes in lane 0's EXEC only, the
/// program restores EXEC afterwards with `s_mov_b64 exec, -1`): in a wave64 stage on a
/// 32-lane host, the vector stores after the restore must run in both host halves.
#[test]
fn wave64_cmpx_gated_atomic_leaves_the_upper_half_after_exec_restore() {
    let mut lines = CS_BUFFER.to_vec();
    lines.extend([
        "[w64] v_cmp_lt_u32 vcc, 31, v0",
        "[w64] s_bcnt1_i32_b64 s4, vcc",
        "[w64] v_cmpx_eq_u32 0, v0",
        "v_mov_b32_e32 v1, s4",
        "v_mov_b32_e32 v2, v1",
        "[w64] v_mov_b32_e32 v1, 0",
        "buffer_atomic_add v2, v1, s[12:15], 0 offen offset:16 glc",
        "[w64] s_mov_b64 exec, -1",
        "[w64] s_waitcnt vmcnt(0)",
        "s_buffer_load_dword s5, s[12:15], 0x10",
        "s_waitcnt lgkmcnt(0)",
        "v_lshlrev_b32 v1, 2, v0",
        "v_mov_b32_e32 v4, s5",
        "buffer_store_dword v4, v1, s[12:15], 0 offen",
    ]);
    let p = cs_blob(&lines, &CsSpec::new(4 << 1, [64, 1, 1]));
    let t = io::translate_stage(&p, &[], None, 32).unwrap();
    validate(&t.words);
    let Some(g) = device() else { return };
    let _lock = super::GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (out, _) = g
        .run_stage(&t.words, [1, 1, 1], &[], &[], &[], 128)
        .unwrap();
    for (lane, v) in out.iter().enumerate().take(64) {
        assert_eq!(*v, 32, "lane {lane}'s readback of the counter");
    }
}
