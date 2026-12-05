//! Retain the original expression of a scalar floating reduction, without reassociation.
use super::*;

#[derive(Clone, Debug)]
pub enum OrderedNode {
    Lane(u8),
    Constant(u32),
    Apply(usize, usize),
}

#[derive(Clone, Debug)]
pub struct OrderedReduction {
    pub nodes: Vec<OrderedNode>,
    pub root: usize,
}

struct Trace<'a> {
    f: &'a Func,
    leaf: Val,
    op: WaveOp,
    block: BlockId,
    first: usize,
    last: usize,
    nodes: Vec<OrderedNode>,
    memo: HashMap<(Val, usize), usize>,
}

impl Trace<'_> {
    fn node(&mut self, node: OrderedNode) -> Option<usize> {
        // Bound proof memory and emitted expressions; oversized graphs stay refused.
        if self.nodes.len() >= 4096 {
            return None;
        }
        let n = self.nodes.len();
        self.nodes.push(node);
        Some(n)
    }

    fn source(&mut self, src: Src, lane: usize, depth: usize) -> Option<usize> {
        match src {
            Src::Const(c) => self.node(OrderedNode::Constant(c)),
            Src::Val(v) => self.value(v, lane, depth + 1),
            _ => None,
        }
    }

    fn value(&mut self, v: Val, lane: usize, depth: usize) -> Option<usize> {
        if depth > 128 || lane >= 64 {
            return None;
        }
        if let Some(&node) = self.memo.get(&(v, lane)) {
            return Some(node);
        }
        let node = if v == self.leaf {
            self.node(OrderedNode::Lane(lane as u8))?
        } else {
            let ValDef::Inst { block, index } = self.f.vals[v.0 as usize].def else {
                return None;
            };
            if block != self.block || index <= self.first || index > self.last {
                return None;
            }
            let f = self.f;
            let i = &f.blocks[block].insts[index];
            if i.dsts.first()?.1 != v || !plain_mods(i) {
                return None;
            }
            let n = i.instr.name();
            if i.instr.mods.opsel_hi != 0
                || (n.starts_with("v_permlane") && i.instr.mods.opsel & !3 != 0)
                || (!n.starts_with("v_permlane") && i.instr.mods.opsel != 0)
            {
                return None;
            }
            let src = *i.srcs.first()?.first()?;
            let exec = |r| {
                i.imps
                    .iter()
                    .find(|(reg, _)| *reg == r)
                    .and_then(|(_, s)| exec_const(self.f, *s))
            };
            let mask = if matches!(i.dsts[0].0, Reg::V(_)) || n == "v_readfirstlane_b32" {
                u64::from(exec(Reg::ExecLo)?) | u64::from(exec(Reg::ExecHi)?) << 32
            } else {
                u64::MAX
            };
            let old = i
                .imps
                .iter()
                .find(|(r, _)| *r == i.dsts[0].0)
                .map(|(_, s)| *s);
            if mask >> lane & 1 == 0 {
                self.source(old?, lane, depth)?
            } else if n == "v_readlane_b32" || n == "v_readfirstlane_b32" {
                if !matches!(i.dsts[0].0, Reg::S(_)) {
                    return None;
                }
                let from = if n == "v_readfirstlane_b32" {
                    if mask == 0 {
                        return None;
                    }
                    mask.trailing_zeros() as usize
                } else {
                    let Src::Const(c) = *i.srcs.get(1)?.first()? else {
                        return None;
                    };
                    c as usize & 63
                };
                self.source(src, from, depth)?
            } else if n == "v_permlane16_b32" || n == "v_permlanex16_b32" {
                let (Src::Const(c1), Src::Const(c2)) =
                    (*i.srcs.get(1)?.first()?, *i.srcs.get(2)?.first()?)
                else {
                    return None;
                };
                let row = (lane >> 4) ^ usize::from(n == "v_permlanex16_b32");
                let selector = if lane & 15 < 8 { c1 } else { c2 };
                let from = row * 16 + (selector >> (4 * (lane & 7)) & 15) as usize;
                if mask >> from & 1 == 0 && i.instr.mods.opsel & 1 == 0 {
                    if i.instr.mods.opsel & 2 != 0 {
                        self.node(OrderedNode::Constant(0))?
                    } else {
                        self.source(old?, lane, depth)?
                    }
                } else {
                    self.source(src, from, depth)?
                }
            } else {
                if !matches!(i.dsts[0].0, Reg::V(_)) {
                    return None;
                }
                let from = if let Some(d) = i.instr.dpp {
                    if d.src0_neg || d.src0_abs || d.src1_neg || d.src1_abs {
                        return None;
                    }
                    if !dpp_enabled(&d, lane) {
                        let node = self.source(old?, lane, depth)?;
                        self.memo.insert((v, lane), node);
                        return Some(node);
                    }
                    match dpp_source(&d, lane).ok()? {
                        Some(j) if j < 64 && (d.fi || mask >> j & 1 != 0) => Some(j),
                        _ if d.bound_ctrl => None,
                        _ => {
                            let node = self.source(old?, lane, depth)?;
                            self.memo.insert((v, lane), node);
                            return Some(node);
                        }
                    }
                } else {
                    Some(lane)
                };
                let a = if let Some(from) = from {
                    self.source(src, from, depth)?
                } else {
                    self.node(OrderedNode::Constant(0))?
                };
                if n == "v_mov_b32" {
                    a
                } else {
                    if WaveOp::of(n) != Some(self.op) {
                        return None;
                    }
                    let b = self.source(*i.srcs.get(1)?.first()?, lane, depth)?;
                    self.node(OrderedNode::Apply(a, b))?
                }
            }
        };
        self.memo.insert((v, lane), node);
        Some(node)
    }
}

/// Scalar results broadcast one fixed console lane's original expression. Vector
/// results may have different orders in different lanes and retain their refusal.
pub fn ordered_reduction(f: &Func, i: &Inst, op: WaveOp, leaf: Val) -> Option<OrderedReduction> {
    if f.wave32 || !matches!(i.dsts.first()?.0, Reg::S(_)) {
        return None;
    }
    let ValDef::Inst {
        block,
        index: first,
    } = f.vals[leaf.0 as usize].def
    else {
        return None;
    };
    let ValDef::Inst {
        block: last_block,
        index: last,
    } = f.vals[i.dsts[0].1 .0 as usize].def
    else {
        return None;
    };
    if block != last_block || first >= last {
        return None;
    }
    let mut trace = Trace {
        f,
        leaf,
        op,
        block,
        first,
        last,
        nodes: Vec::new(),
        memo: HashMap::default(),
    };
    let root = trace.value(i.dsts[0].1, 0, 0)?;
    Some(OrderedReduction {
        nodes: trace.nodes,
        root,
    })
}
