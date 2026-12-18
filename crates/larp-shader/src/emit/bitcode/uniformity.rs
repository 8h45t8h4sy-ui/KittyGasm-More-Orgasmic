//! Conservative uniformity proofs for values and loop recurrences, and the dominance and loop
//! structure they read. Analyses only: nothing here changes a module.
//!
//! Ported from KittyGasm v0.6.3 (`emit/bitcode/uniformity.rs`, GPL-3.0-or-later) and fitted
//! to our IR. Differences:
//! - Their file also holds `pass_read_lane_elim`, a pass that replaces `waveReadLaneFirst`; it
//!   changes shaders, so it comes with the other D2 passes.
//! - Whether the host's slot tables count as uniform is an argument, not their environment switch
//!   (`LARP_E3_UNIFORM_VIEWID`): AGENTS.md allows no new `LARP_*` variables.
//! - Their `is_host_table_handle` also accepts the promoted-binding spaces (flat tables, promoted
//!   CBVs); we have no such model, so only the root slot tables count here.
//!
//! "Uniform across every active lane of the group" holds for any wave width: nothing here counts
//! lanes. Where a wave is the whole group (a group that fits one wave) is decided by
//! [`super::uniform_analysis::Scope::of_context`], not here.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashSet;

use super::opt::Tree;
use super::{Const, Module, Op, Term, V};

/// Whether `v` is provably uniform across every active lane of the group. With `tables`, a load
/// from one of the host's slot tables (`SLOT_TABLES`, `SLOT_SHIFTS`, `SLOT_STRIDES`) at a uniform
/// index counts as uniform: the host fills them before the dispatch and nothing writes them.
pub(super) fn uniform(m: &Module, v: V, memo: &mut [Option<bool>], depth: u32, tables: bool) -> bool {
    match v {
        V::Const(i) => match &m.consts[i as usize].1 {
            Const::Undef => false,
            Const::Aggregate(fields) => fields.iter().all(|&i| uniform(m, V::Const(i), memo, depth, tables)),
            _ => true,
        },
        V::Inst(i) if depth != 0 => {
            let i = i as usize;
            if let Some(value) = memo[i] {
                return value;
            }
            let mut same = |v| uniform(m, v, memo, depth - 1, tables);
            let value = match &m.insts[i].op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) => same(*a) && same(*b),
                Op::Cast(_, v) | Op::Extract(v, _) => same(*v),
                Op::Select(c, a, b) => same(*c) && same(*a) && same(*b),
                Op::Call(f, args) => {
                    let name = m.funcs[*f as usize].name.as_str();
                    // (the derivative opcodes 83 to 86 read the neighbouring lanes)
                    let pure_unary = name.starts_with("dx.op.unary.")
                        && !args
                            .first()
                            .and_then(|&op| m.int_k(op))
                            .is_some_and(|(_, code)| matches!(code, 83..=86));
                    // Wave operations are uniform only within one dynamic loop iteration, which
                    // this context-free test cannot know: it admits the host's slot-table loads
                    // and nothing wave-derived.
                    let slot_table_load = tables
                        && name.starts_with("dx.op.rawBufferLoad.")
                        && args.len() >= 3
                        && m.is_uniform_slot_table_handle(args[1])
                        && same(args[1])
                        && same(args[2]);
                    if slot_table_load {
                        true
                    } else {
                        (matches!(
                            name,
                            "dx.op.groupId.i32"
                                | "dx.op.createHandleFromBinding"
                                | "dx.op.createHandle"
                                | "dx.op.createHandleFromHeap"
                                | "dx.op.annotateHandle"
                                | "dx.op.binaryWithTwoOuts.i32"
                        ) || name.starts_with("dx.op.cbufferLoadLegacy.")
                            || name.starts_with("dx.op.getDimensions.")
                            || name.starts_with("dx.op.binary.")
                            || pure_unary
                            || name.starts_with("dx.op.tertiary."))
                            && args.iter().copied().all(same)
                    }
                }
                _ => false,
            };
            memo[i] = Some(value);
            value
        }
        _ => false,
    }
}

/// Natural loop with a single outside entry (`entry -> header`) and reducible body.
pub(super) struct Loop {
    pub(super) header: usize,
    pub(super) entry: usize,
    pub(super) body: HashSet<usize>,
}

/// Dominance, loop nesting, and SSA definition placement for a [`Module`].
pub(super) struct Control {
    pub(super) tree: Tree,
    pub(super) owner: Vec<usize>,
    pub(super) loops: Vec<Loop>,
    spans: Vec<(usize, usize)>,
    containing: Vec<Vec<usize>>,
    reducible: bool,
}

impl Control {
    /// Analyzes dominance intervals and natural loops of `m`.
    pub(super) fn new(m: &Module) -> Self {
        let tree = m.dominator_tree();
        let mut spans = vec![(0, 0); m.blocks.len()];
        let mut sequence = 0;
        let mut work = vec![(0, false)];
        while let Some((b, exit)) = work.pop() {
            if exit {
                spans[b].1 = sequence;
            } else {
                spans[b].0 = sequence;
                sequence += 1;
                work.push((b, true));
                work.extend(tree.children[b].iter().rev().map(|&child| (child, false)));
            }
        }
        let mut owner = vec![usize::MAX; m.insts.len()];
        for &b in &tree.order {
            for &i in m.blocks[b].body.iter().chain(&m.blocks[b].phis) {
                owner[i as usize] = b;
            }
        }
        let mut rank = vec![0; m.blocks.len()];
        for (i, &b) in tree.order.iter().enumerate() {
            rank[b] = i;
        }
        let mut control = Self {
            tree,
            owner,
            loops: Vec::new(),
            spans,
            containing: vec![Vec::new(); m.blocks.len()],
            reducible: true,
        };
        for &header in &control.tree.order {
            let (mut pending, entries): (Vec<_>, Vec<_>) = control.tree.preds[header]
                .iter()
                .copied()
                .partition(|&p| control.dominates(header, p));
            control.reducible &= entries.iter().all(|&p| rank[p] < rank[header]);
            if pending.is_empty() {
                continue;
            }
            let mut body = HashSet::from([header]);
            while let Some(b) = pending.pop() {
                if body.insert(b) {
                    pending.extend(control.tree.preds[b].iter().copied());
                }
            }
            for &b in &body {
                control.containing[b].push(header);
            }
            if let [entry] = entries[..]
                && body.iter().all(|&b| control.dominates(header, b))
            {
                control.loops.push(Loop { header, entry, body });
            }
        }
        control
    }

    pub(super) fn dominates(&self, a: usize, b: usize) -> bool {
        self.spans[a].0 <= self.spans[b].0 && self.spans[b].0 < self.spans[a].1
    }

    pub(super) fn available(&self, v: V, block: usize) -> bool {
        match v {
            V::Inst(i) => {
                let owner = self.owner[i as usize];
                owner != usize::MAX && self.dominates(owner, block)
            }
            _ => true,
        }
    }

    /// A wave value defined in a loop may come from a different iteration in each lane after the
    /// exit reconverges. Within that loop, a dominated use can only see the defining dynamic
    /// iteration.
    pub(super) fn same_iteration(&self, from: usize, to: usize) -> bool {
        from == to
            || (self.reducible
                && self.dominates(from, to)
                && self.containing[from].iter().all(|header| self.containing[to].contains(header)))
    }

    /// The loop-header phis proved uniform, per instruction (`None`: not proved): a phi whose
    /// incoming values are uniform on the assumption that its siblings are, in a loop whose exits
    /// and back edge are uniform branches.
    pub(super) fn uniform_phis(&self, m: &Module, tables: bool) -> Vec<Option<bool>> {
        let mut proven = vec![None; m.insts.len()];
        for lp in &self.loops {
            let mut phis = m.blocks[lp.header].phis.clone();
            while !phis.is_empty() {
                let mut assumed = proven.clone();
                for &i in &phis {
                    assumed[i as usize] = Some(true);
                }
                let mut same = |v| uniform(m, v, &mut assumed, 48, tables);
                let count = phis.len();
                phis.retain(|&i| {
                    let Op::Phi(incoming) = &m.insts[i as usize].op else {
                        unreachable!()
                    };
                    incoming.iter().all(|&(v, _)| same(v))
                });
                if phis.len() != count {
                    continue;
                }
                // A varying exit or backedge can desynchronize otherwise identical recurrences.
                let mut body: Vec<usize> = lp.body.iter().copied().collect();
                body.sort_unstable();
                if body.into_iter().all(|b| match m.blocks[b].term {
                    Some(Term::CondBr(c, t, f)) if t != f => same(c),
                    _ => true,
                }) {
                    for i in phis {
                        proven[i as usize] = Some(true);
                    }
                }
                break;
            }
        }
        proven
    }
}

impl Module {
    /// Whether `h` is a handle to one of the host's slot tables: `annotateHandle` of
    /// `createHandleFromBinding` of the root-CBV space's register `SLOT_TABLES`, `SLOT_SHIFTS`
    /// or `SLOT_STRIDES`.
    pub(super) fn is_uniform_slot_table_handle(&self, h: V) -> bool {
        use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};
        let V::Inst(a) = h else { return false };
        let Op::Call(fa, a_args) = &self.insts[a as usize].op else {
            return false;
        };
        if self.funcs[*fa as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Inst(b)) = a_args.get(1) else {
            return false;
        };
        let Op::Call(fb, b_args) = &self.insts[b as usize].op else {
            return false;
        };
        if self.funcs[*fb as usize].name != "dx.op.createHandleFromBinding" {
            return false;
        }
        let Some(&V::Const(bind)) = b_args.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return false;
        };
        let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
            Const::Int(x) => Some(x as u64 & 0xffff_ffff),
            _ => None,
        };
        let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
        field(0).is_some_and(|s| tables.contains(&s)) && field(2) == Some(u64::from(ROOT_CBV_SPACE)) && field(3) == Some(0)
    }

    /// The host-table handle test the analyses use (theirs also took the promoted-binding spaces).
    pub(super) fn is_host_table_handle(&self, h: V) -> bool {
        self.is_uniform_slot_table_handle(h)
    }

    /// `(kind, components)` from `dx.op.annotateHandle`'s properties, if `h` is one.
    pub(super) fn handle_annotation(&self, h: V) -> Option<(i64, i64)> {
        let V::Inst(a) = h else { return None };
        let Op::Call(f, args) = &self.insts[a as usize].op else {
            return None;
        };
        if self.funcs.get(*f as usize).is_none_or(|func| func.name != "dx.op.annotateHandle") {
            return None;
        }
        let V::Const(props) = *args.get(2)? else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
            return None;
        };
        match (&self.consts[*fields.first()? as usize].1, &self.consts[*fields.get(1)? as usize].1) {
            (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
            _ => None,
        }
    }

    /// Whether `h` may be a UAV: kind bit `0x1000`, or unknown (no annotation).
    pub(super) fn is_uav_handle(&self, h: V) -> bool {
        self.handle_annotation(h).is_none_or(|(kind, _)| kind & 0x1000 != 0)
    }

    /// The global a pointer is built on (through up to 8 `getelementptr`s).
    fn base_global(&self, mut ptr: V) -> Option<u32> {
        for _ in 0..8 {
            match ptr {
                V::Global(g) => return Some(g),
                V::Inst(i) => match &self.insts[i as usize].op {
                    Op::Gep(_, base, _) => ptr = *base,
                    _ => return None,
                },
                _ => return None,
            }
        }
        None
    }

    /// Whether `ptr` points into a constant table (a global with an initialiser).
    pub(super) fn is_const_global_ptr(&self, ptr: V) -> bool {
        self.base_global(ptr).is_some_and(|g| self.globals[g as usize].init.is_some())
    }

    /// Whether the program holds a store to a buffer or an atomic (texture stores change no buffer).
    pub(super) fn has_any_buffer_stores(&self) -> bool {
        self.blocks.iter().flat_map(|b| &b.body).any(|&i| {
            let Op::Call(f, _) = &self.insts[i as usize].op else {
                return false;
            };
            let name = self.funcs[*f as usize].name.as_str();
            let name = name.strip_prefix("dx.op.").unwrap_or(name);
            name.starts_with("bufferStore") || name.starts_with("rawBufferStore") || name.starts_with("atomic")
        })
    }
}
