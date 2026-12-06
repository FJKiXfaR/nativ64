//! A counted loop must end at its own exit: RADV (Mesa 25.0) completely unrolled a loop with two
//! counted exits (the program's `s_cmp_eq` and the trip limit) into code that never left it.
//! The shapes are the title's compute module with a loop of five bodies that rotate an index
//! and a bit offset through three SGPRs.
use super::super::Reg;
use super::super::{func, on_gpu, runner, structure, translate, validate, Out};

fn lines(variant: usize) -> Vec<String> {
    let body: &[&str] = match variant {
        // a plain counter stepping by 5
        0 => &["s_add_i32 s11, s11, 5"],
        // by 1, five times
        1 => &["s_add_i32 s11, s11, 1"; 5],
        // alternating registers
        2 => &[
            "s_add_i32 s10, s11, 1",
            "s_add_i32 s11, s10, 1",
            "s_add_i32 s10, s11, 1",
            "s_add_i32 s11, s10, 1",
            "s_add_i32 s10, s11, 1",
            "s_add_i32 s11, s10, 1",
            "s_add_i32 s10, s11, 1",
            "s_add_i32 s11, s10, 1",
            "s_add_i32 s10, s11, 1",
            "s_add_i32 s11, s10, 1",
        ],
        // the title's: an index and a bit offset in three registers
        _ => &[
            "s_add_i32 s10, s12, 4",
            "s_add_i32 s12, s11, 1",
            "s_add_i32 s11, s10, 4",
            "s_add_i32 s12, s12, 1",
            "s_add_i32 s10, s11, 4",
            "s_add_i32 s12, s12, 1",
            "s_add_i32 s11, s10, 4",
            "s_add_i32 s10, s12, 1",
            "s_add_i32 s12, s11, 4",
            "s_add_i32 s11, s10, 1",
        ],
    };
    let mut v: Vec<String> = vec![
        "s_mov_b32 s11, 1".into(),
        "s_movk_i32 s12, 0x44".into(),
        "s_mov_b32 s4, 0".into(),
        // loop head
        "s_add_u32 s4, s4, 1".into(),
    ];
    v.extend(body.iter().map(|l| l.to_string()));
    let exit = if variant == 2 { 11 } else { 16 };
    v.push(format!("s_cmp_eq_u32 s11, {exit}"));
    let n = v.len() - 3 + 1; // from the head to the branch inclusive
    v.push(format!("s_cbranch_scc0 -{n}"));
    v
}

fn module(l: &[String]) -> (Vec<String>, crate::shader::spirv::emit::Probe) {
    let w: Vec<String> = l.iter().map(|x| format!("[w64] {x}")).collect();
    let refs: Vec<&str> = w.iter().map(String::as_str).collect();
    let f = func(&refs);
    let p = translate(&f, &structure(&f).unwrap()).unwrap();
    validate(&p.words);
    (w, p)
}

#[test]
fn counted_loops_end_at_their_exit_on_the_device() {
    // (variant, trips)
    for (variant, trips) in [(0, 3), (1, 3), (2, 1), (3, 3)] {
        let (w, p) = module(&lines(variant));
        let refs: Vec<&str> = w.iter().map(String::as_str).collect();
        let want: Out = [((Reg::S(4), false), trips)].into();
        on_gpu(&runner(&p), &p, &refs, &[], &want);
    }
}

#[test]
fn a_looping_construct_is_not_unrolled() {
    let (_, p) = module(&lines(1));
    // OpLoopMerge (246): merge, continue, loop control (DontUnroll = 2)
    let mut at = 5;
    let mut controls = Vec::new();
    while at < p.words.len() {
        let (count, op) = ((p.words[at] >> 16) as usize, p.words[at] & 0xffff);
        if op == 246 {
            controls.push(p.words[at + 3]);
        }
        at += count;
    }
    assert!(!controls.is_empty());
    assert!(controls.iter().all(|&c| c == 2), "{controls:?}");
}
