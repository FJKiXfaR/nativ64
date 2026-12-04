//! Interpreter shared by stage resource tests. Unmapped reads fail immediately.
use super::*;
use std::collections::HashMap;

pub(super) const PUSH: u64 = 0x1_0000_0000;
#[derive(Clone, Copy, Debug)]
enum Ptr {
    Cell(u32),
    Push,
    Root(u32, u32),
    Mem(u64),
    Out(u32),
    Input,
}

#[derive(Default)]
pub(super) struct Vm {
    pub(super) mem: HashMap<u64, u32>,
    /// `(member, index)` of the root block.
    pub(super) root: HashMap<(u32, u32), u64>,
    pub(super) out_base: Option<u64>,
}

impl Vm {
    /// Runs the entry point; its four exported or output-buffer dwords.
    pub(super) fn run(&self, words: &[u32]) -> [u32; 4] {
        let ins = insts(words);
        let mut width: HashMap<u32, u32> = HashMap::new();
        let mut vector_type: HashMap<u32, usize> = HashMap::new();
        let mut vector: HashMap<u32, Vec<u64>> = HashMap::new();
        let mut val: HashMap<u32, u64> = HashMap::new();
        let mut ptr: HashMap<u32, Ptr> = HashMap::new();
        let mut storage: HashMap<u32, u32> = HashMap::new();
        let mut cells: HashMap<u32, u64> = HashMap::new();
        let mut body: Vec<&(u32, Vec<u32>)> = Vec::new();
        let mut in_fn = false;
        for i in &ins {
            let (op, o) = (i.0, &i.1);
            match op {
                20 => {
                    width.insert(o[0], 1);
                }
                21 => {
                    width.insert(o[0], o[1]);
                }
                22 => {
                    width.insert(o[0], o[1]);
                }
                23 => {
                    vector_type.insert(o[0], o[2] as usize);
                }
                41 => {
                    val.insert(o[1], 1);
                }
                42 => {
                    val.insert(o[1], 0);
                }
                43 => {
                    let lo = u64::from(o[2]);
                    let hi = if width[&o[0]] == 64 {
                        u64::from(o[3])
                    } else {
                        0
                    };
                    val.insert(o[1], lo | hi << 32);
                }
                54 => in_fn = true,
                56 => in_fn = false,
                59 => {
                    storage.insert(o[1], o[2]);
                    match o[2] {
                        6 | 7 => {
                            cells.insert(o[1], o.get(3).map_or(0, |c| val[c]));
                            ptr.insert(o[1], Ptr::Cell(o[1]));
                        }
                        9 => {
                            ptr.insert(o[1], Ptr::Push);
                        }
                        3 => {
                            ptr.insert(o[1], Ptr::Out(u32::MAX));
                        }
                        1 => {
                            ptr.insert(o[1], Ptr::Input);
                        }
                        c => panic!("storage class {c}"),
                    }
                }
                _ if in_fn => body.push(i),
                _ => {}
            }
        }
        let mut labels = HashMap::new();
        for (k, i) in body.iter().enumerate() {
            if i.0 == 248 {
                labels.insert(i.1[0], k);
            }
        }
        let mut out = [0u32; 4];
        let (mut pc, mut prev, mut here) = (0usize, 0u32, 0u32);
        let mut steps = 0;
        loop {
            steps += 1;
            assert!(steps < 100_000, "the program does not end");
            let (op, o) = (body[pc].0, &body[pc].1);
            pc += 1;
            let w = |t: u32| -> u64 {
                match width[&t] {
                    64 => u64::MAX,
                    n => (1u64 << n) - 1,
                }
            };
            let bin = |f: &dyn Fn(u64, u64) -> u64, val: &mut HashMap<u32, u64>| {
                let r = f(val[&o[2]], val[&o[3]]) & w(o[0]);
                val.insert(o[1], r);
            };
            match op {
                // OpFunction's block parameters and the debug-only ops carry no value
                248 => {
                    prev = here;
                    here = o[0];
                }
                247 | 246 => {}
                249 => {
                    pc = labels[&o[0]];
                }
                250 => {
                    pc = labels[&if val[&o[0]] != 0 { o[1] } else { o[2] }];
                }
                253 => return out,
                245 => {
                    let v = o[2..]
                        .chunks(2)
                        .find(|p| p[1] == prev)
                        .unwrap_or_else(|| panic!("a phi without its predecessor"))[0];
                    val.insert(o[1], val[&v]);
                }
                65 => {
                    let idx: Vec<u32> = o[3..].iter().map(|k| val[k] as u32).collect();
                    let p = match ptr[&o[2]] {
                        Ptr::Push => Ptr::Push,
                        Ptr::Out(_) => Ptr::Out(idx[0]),
                        Ptr::Mem(_) | Ptr::Root(..) => Ptr::Root(idx[0], *idx.get(1).unwrap_or(&0)),
                        p => panic!("access chain on {p:?}"),
                    };
                    ptr.insert(o[1], p);
                }
                120 => {
                    let a = val[&o[2]];
                    ptr.insert(
                        o[1],
                        if a == PUSH {
                            Ptr::Root(u32::MAX, 0)
                        } else {
                            Ptr::Mem(a)
                        },
                    );
                }
                117 => {
                    let address = match ptr[&o[2]] {
                        Ptr::Root(u32::MAX, 0) => PUSH,
                        Ptr::Mem(a) => a,
                        p => panic!("pointer conversion on {p:?}"),
                    };
                    val.insert(o[1], address);
                }
                61 => {
                    if let Some(&n) = vector_type.get(&o[0]) {
                        assert!(matches!(ptr[&o[2]], Ptr::Input));
                        vector.insert(o[1], vec![0; n]);
                        continue;
                    }
                    let v = match ptr[&o[2]] {
                        Ptr::Cell(c) => cells[&c],
                        Ptr::Push => PUSH,
                        Ptr::Input => 0,
                        Ptr::Root(m, k) => *self
                            .root
                            .get(&(m, k))
                            .unwrap_or_else(|| panic!("root member {m}[{k}] not set")),
                        Ptr::Mem(a) => u64::from(
                            *self
                                .mem
                                .get(&a)
                                .unwrap_or_else(|| panic!("read of unmapped memory {a:#x}")),
                        ),
                        p => panic!("load of {p:?}"),
                    };
                    val.insert(o[1], v & w(o[0]));
                }
                80 => {
                    vector.insert(o[1], o[2..].iter().map(|id| val[id]).collect());
                }
                81 => {
                    val.insert(o[1], vector[&o[2]][o[3] as usize]);
                }
                62 => match ptr[&o[0]] {
                    Ptr::Cell(c) => {
                        cells.insert(c, val[&o[1]]);
                    }
                    Ptr::Out(k) => out[k as usize] = val[&o[1]] as u32,
                    Ptr::Mem(a) => {
                        let base = self.out_base.expect("an output buffer");
                        let data = vector
                            .get(&o[1])
                            .cloned()
                            .unwrap_or_else(|| vec![val[&o[1]]]);
                        assert!(
                            a >= base && a + 4 * data.len() as u64 <= base + 16 && a % 4 == 0,
                            "store at {a:#x}"
                        );
                        for (j, value) in data.into_iter().enumerate() {
                            out[((a - base) / 4) as usize + j] = value as u32;
                        }
                    }
                    p => panic!("store to {p:?}"),
                },
                124 | 113 | 114 => {
                    let v = val[&o[2]] & w(o[0]);
                    val.insert(o[1], v);
                }
                112 => {
                    let v = (val[&o[2]] as u32 as f32).to_bits();
                    val.insert(o[1], u64::from(v));
                }
                128 => bin(&|a, b| a.wrapping_add(b), &mut val),
                130 => bin(&|a, b| a.wrapping_sub(b), &mut val),
                132 => bin(&|a, b| a.wrapping_mul(b), &mut val),
                134 => bin(&|a, b| a / b, &mut val),
                166 => bin(&|a, b| u64::from(a != 0 || b != 0), &mut val),
                167 => bin(&|a, b| u64::from(a != 0 && b != 0), &mut val),
                168 => {
                    let v = u64::from(val[&o[2]] == 0);
                    val.insert(o[1], v);
                }
                169 => {
                    let v = if val[&o[2]] != 0 {
                        val[&o[3]]
                    } else {
                        val[&o[4]]
                    };
                    val.insert(o[1], v);
                }
                170 => bin(&|a, b| u64::from(a == b), &mut val),
                171 => bin(&|a, b| u64::from(a != b), &mut val),
                172 => bin(&|a, b| u64::from(a > b), &mut val),
                174 => bin(&|a, b| u64::from(a >= b), &mut val),
                176 => bin(&|a, b| u64::from(a < b), &mut val),
                178 => bin(&|a, b| u64::from(a <= b), &mut val),
                194 => bin(&|a, b| a >> b, &mut val),
                196 => bin(&|a, b| a << b, &mut val),
                197 => bin(&|a, b| a | b, &mut val),
                198 => bin(&|a, b| a ^ b, &mut val),
                199 => bin(&|a, b| a & b, &mut val),
                200 => {
                    let v = !val[&o[2]] & w(o[0]);
                    val.insert(o[1], v);
                }
                op => panic!("the interpreter has no OpCode {op}"),
            }
        }
    }
}
