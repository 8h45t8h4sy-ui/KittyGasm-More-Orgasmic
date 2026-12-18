//! The uniformity analysis: for each value of a DXIL module, how widely its value is the same
//! across lanes, as a [`Level`], at its definition and at each block that reads it (a value
//! defined in a loop differs between lanes once they leave it at different iterations).
//!
//! - [`Level::Group`]: the same in every lane of the thread group;
//! - [`Level::Wave`]: the same in every lane of a wave (a wave read, a ballot);
//! - [`Level::Divergent`]: may differ between lanes of a wave.
//!
//! Analysis only: nothing here changes a module. Ported from KittyGasm v0.6.3
//! (`emit/bitcode/uniform_analysis.rs`, GPL-3.0-or-later). Differences:
//! - No solution cache (`UniformityCache`) yet: no pass asks twice. It comes with the first pass
//!   that does.
//! - Whether the host's slot tables count as uniform is the [`Scope`], not their environment
//!   switch (`LARP_E3_UNIFORM_VIEWID`): AGENTS.md allows no new `LARP_*` variables.
//!   [`Scope::plain`] does not trust them; [`Scope::tables`] does.
//! - Their corpus oracle (a test tool that compares the analysis with NVIDIA runs, read from
//!   `LARP_UNIFORM_ORACLE_*`) is not ported.
//!
//! Wave width: the only place it enters is [`Scope::of_context`], which says whether a thread
//! group fits in one wave, so that [`Level::Wave`] and [`Level::Group`] are the same thing. It
//! takes the narrower of the shader's required wave size and the host's widest wave, and 32 when
//! the shader requires none: on AMD the driver may run such a shader at wave 32 or wave 64, so
//! only a group of 32 or fewer threads is certain to fit one wave. Everything else is the same
//! for every width.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;

use super::opt::{OptContext, Tree, resolve};
use super::{Module, Op, Term, TypeDef, V, for_each_operand, successors};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Level {
    Group,
    Wave,
    Divergent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Scope {
    /// The host's slot tables (`SLOT_TABLES`, `SLOT_SHIFTS`, `SLOT_STRIDES`) are the same in every lane.
    pub(super) host_tables: bool,
    /// A wave is the whole thread group, so wave-uniform is group-uniform.
    pub(super) wave_is_group: bool,
}

impl Scope {
    /// Trusts nothing about the host.
    pub(super) fn plain() -> Self {
        Self { host_tables: false, wave_is_group: false }
    }

    /// Trusts the host's slot tables.
    pub(super) fn tables() -> Self {
        Self { host_tables: true, wave_is_group: false }
    }

    /// For the shader `ctx` describes: the host's slot tables are trusted, and a wave is the whole
    /// group when the shader is a compute shader whose group fits in one wave of the narrowest
    /// width it may run at: the wave size it requires, else the host's narrowest wave (32 on AMD
    /// and NVIDIA, 8 or 16 on Intel Arc), else none (host not known). KittyGasm took 32 where the shader
    /// requires none, which an Arc card's 16-lane waves break.
    pub(super) fn of_context(ctx: &OptContext) -> Self {
        Self { host_tables: true, wave_is_group: single_wave_group(ctx) }
    }
}

/// A compute shader whose thread group is sure to run as one wave ([`Scope::of_context`]).
pub(super) fn single_wave_group(ctx: &OptContext) -> bool {
    let threads = ctx.threads.map(|t| t[0].saturating_mul(t[1]).saturating_mul(t[2])).unwrap_or(0);
    let wave = match ctx.wave_size {
        // Required: that width, never wider than the host's (32 where the host is not known).
        Some(w) => w.min(if ctx.host_wave == 0 { 32 } else { ctx.host_wave }),
        None => ctx.host_min_wave,
    };
    ctx.is_compute && threads > 0 && threads <= wave
}

impl Module {
    /// For `larp translate --verify`: the analysis agrees with itself on this module, in each scope.
    /// Checked: no value is defined at a higher level than any of its uses; at the fixed point an
    /// arithmetic value is at least as varying as each operand where it is defined; every thread
    /// or lane id is divergent. `Err` says which value and why.
    pub(super) fn check_uniformity(&self) -> Result<(), String> {
        let scopes = [Scope::plain(), Scope::tables(), Scope { host_tables: true, wave_is_group: true }];
        scopes.into_iter().try_for_each(|scope| self.check_analysis(&UniformAnalysis::new(self, scope)))
    }

    fn check_analysis(&self, ua: &UniformAnalysis) -> Result<(), String> {
        let scope = ua.scope;
        for (b, blk) in self.blocks.iter().enumerate() {
            if ua.rank[b] == usize::MAX {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                let v = V::Inst(i);
                let at = |why: &str| format!("{scope:?} %{i} in block {b}: {why}");
                if ua.defined_level(v) > ua.level(v) {
                    return Err(at("defined at a higher level than its uses"));
                }
                let op = &self.insts[i as usize].op;
                if ua.reducible && matches!(op, Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Gep(..)) {
                    let mut widest = Level::Group;
                    for_each_operand(op, |o| widest = widest.max(ua.at_raw(o, b)));
                    if widest > ua.def[i as usize] {
                        return Err(at("less varying than an operand (not a fixed point)"));
                    }
                }
                if let Op::Call(f, _) = op {
                    let name = self.funcs[*f as usize].name.as_str();
                    let lane_id = name.starts_with("dx.op.threadId")
                        || name.starts_with("dx.op.flattenedThreadIdInGroup")
                        || name.starts_with("dx.op.waveGetLaneIndex");
                    if lane_id && ua.def[i as usize] != Level::Divergent {
                        return Err(at("a thread or lane id that is not divergent"));
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(PartialEq)]
struct Cycle {
    header: usize,
    parent: Option<usize>,
    depth: u32,
    member: Vec<bool>,
    latches: Vec<usize>,
    exits: Vec<(usize, usize)>,
    rets: Vec<usize>,
}

#[derive(Default, PartialEq)]
struct Spread {
    joins: Vec<usize>,
    cycles: Vec<usize>,
    headers: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Fork {
    Branch(usize),
    Exit(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Pure,
    Uniform,
    Ballot,
    Copy,
    LaneAt,
    Reduce,
    Bits,
    RawLoad,
    Varying,
}

fn classify(m: &Module, f: u32, args: &[V]) -> Class {
    let name = m.funcs[f as usize].name.as_str();
    let Some(short) = name.strip_prefix("dx.op.") else {
        return Class::Varying;
    };
    let family = short.split('.').next().unwrap_or(short);
    let derivative = args
        .first()
        .and_then(|&op| m.int_k(op))
        .is_some_and(|(_, code)| matches!(code, 83..=86));
    match family {
        "groupId" | "waveGetLaneCount" => Class::Uniform,
        "waveActiveBallot" => Class::Ballot,
        "waveReadLaneFirst" | "waveAnyTrue" | "waveAllTrue" | "waveActiveAllEqual" => Class::Copy,
        "waveReadLaneAt" => Class::LaneAt,
        "waveActiveOp" => Class::Reduce,
        "waveActiveBit" => Class::Bits,
        "rawBufferLoad" => Class::RawLoad,
        "unary" if derivative => Class::Varying,
        "unary" | "unaryBits" | "binary" | "binaryWithTwoOuts" | "binaryWithCarryOrBorrow"
        | "tertiary" | "quaternary" | "makeDouble" | "splitDouble" | "isSpecialFloat"
        | "cbufferLoadLegacy" | "cbufferLoad" | "getDimensions" | "createHandle"
        | "createHandleFromBinding" | "createHandleFromHeap" | "annotateHandle" => Class::Pure,
        _ if family.starts_with("dot") || family.starts_with("legacyF") => Class::Pure,
        _ => Class::Varying,
    }
}

fn table_handle(m: &Module, args: &[V]) -> bool {
    args.get(1)
        .is_some_and(|&h| m.is_host_table_handle(h) || m.is_uniform_slot_table_handle(h))
}

fn lane_op(m: &Module, args: &[V]) -> Option<u64> {
    args.get(2).and_then(|&v| m.int_k(v)).map(|(_, x)| x)
}

fn rlf_source(m: &Module, v: V) -> Option<V> {
    let V::Inst(i) = v else { return None };
    let Op::Call(f, args) = &m.insts[i as usize].op else {
        return None;
    };
    if m.funcs[*f as usize].name.starts_with("dx.op.waveReadLaneFirst.") {
        args.get(1).copied()
    } else {
        None
    }
}

fn find_cycles(m: &Module, tree: &Tree) -> (Vec<Cycle>, Vec<Option<usize>>) {
    let n = m.blocks.len();
    let mut cycles: Vec<Cycle> = Vec::new();
    let mut innermost = vec![None; n];
    for &h in &tree.order {
        let mut latches: Vec<usize> = tree.preds[h]
            .iter()
            .copied()
            .filter(|&p| tree.dominates(h, p))
            .collect();
        latches.sort_unstable();
        latches.dedup();
        if latches.is_empty() {
            continue;
        }
        let mut member = vec![false; n];
        member[h] = true;
        let mut stack = latches.clone();
        while let Some(b) = stack.pop() {
            if !member[b] {
                member[b] = true;
                stack.extend(tree.preds[b].iter().copied());
            }
        }
        let id = cycles.len();
        let parent = innermost[h];
        let depth = parent.map_or(1, |p: usize| cycles[p].depth + 1);
        let mut exits = Vec::new();
        let mut rets = Vec::new();
        for &b in &tree.order {
            if !member[b] {
                continue;
            }
            innermost[b] = Some(id);
            match m.blocks[b].term {
                Some(Term::Ret) => rets.push(b),
                term => {
                    for &s in successors(term).iter() {
                        if !member[s] && !exits.contains(&(b, s)) {
                            exits.push((b, s));
                        }
                    }
                }
            }
        }
        cycles.push(Cycle {
            header: h,
            parent,
            depth,
            member,
            latches,
            exits,
            rets,
        });
    }
    (cycles, innermost)
}

#[derive(PartialEq)]
pub(super) struct UniformAnalysis {
    scope: Scope,
    store_free: bool,
    reducible: bool,
    order: Vec<usize>,
    rank: Vec<usize>,
    preds: Vec<Vec<usize>>,
    owner: Vec<usize>,
    def: Vec<Level>,
    uses: Vec<Level>,
    vary: Vec<Option<usize>>,
    cycles: Vec<Cycle>,
    innermost: Vec<Option<usize>>,
    exit_level: Vec<Level>,
    join_level: Vec<Level>,
    spreads: HashMap<Fork, Spread>,
}

impl UniformAnalysis {
    pub(super) fn new(m: &Module, scope: Scope) -> Self {
        let blocks = m.blocks.len();
        let insts = m.insts.len();
        let mut ua = Self {
            scope,
            store_free: !m.has_any_buffer_stores(),
            reducible: true,
            order: Vec::new(),
            rank: vec![usize::MAX; blocks],
            preds: vec![Vec::new(); blocks],
            owner: vec![usize::MAX; insts],
            def: vec![Level::Group; insts],
            uses: vec![Level::Group; insts],
            vary: vec![None; insts],
            cycles: Vec::new(),
            innermost: vec![None; blocks],
            exit_level: Vec::new(),
            join_level: vec![Level::Group; blocks],
            spreads: HashMap::default(),
        };
        if blocks == 0 {
            return ua;
        }
        let tree = m.dominator_tree();
        for (k, &b) in tree.order.iter().enumerate() {
            ua.rank[b] = k;
            for &i in m.blocks[b].phis.iter().chain(&m.blocks[b].body) {
                ua.owner[i as usize] = b;
            }
        }
        for &b in &tree.order {
            for &s in successors(m.blocks[b].term).iter() {
                if ua.rank[s] <= ua.rank[b] && !tree.dominates(s, b) {
                    ua.reducible = false;
                }
            }
        }
        if ua.reducible {
            (ua.cycles, ua.innermost) = find_cycles(m, &tree);
        }
        ua.exit_level = vec![Level::Group; ua.cycles.len()];
        ua.order = tree.order;
        ua.preds = tree.preds;
        ua.find_vary(m);
        ua.solve(m);
        ua.collect_uses(m);
        ua
    }

    fn depth(&self, cycle: Option<usize>) -> u32 {
        cycle.map_or(0, |c| self.cycles[c].depth)
    }

    fn lift(&self, mut cycle: Option<usize>, block: usize) -> Option<usize> {
        while let Some(c) = cycle {
            if self.cycles[c].member[block] {
                return Some(c);
            }
            cycle = self.cycles[c].parent;
        }
        None
    }

    fn table_load(&self, m: &Module, args: &[V]) -> bool {
        self.scope.host_tables && table_handle(m, args)
    }

    fn steady(&self, m: &Module, i: u32, b: usize) -> bool {
        match &m.insts[i as usize].op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) | Op::Gep(..) => {
                true
            }
            Op::Load(p) => m.is_const_global_ptr(*p),
            Op::Call(f, args) => match classify(m, *f, args) {
                Class::Pure | Class::Uniform => true,
                Class::RawLoad => self.store_free || table_handle(m, args),
                Class::Copy | Class::LaneAt => self.passes_through(args, b),
                Class::Reduce => matches!(lane_op(m, args), Some(2 | 3)) && self.passes_through(args, b),
                Class::Bits => matches!(lane_op(m, args), Some(0 | 1)) && self.passes_through(args, b),
                _ => false,
            },
            _ => false,
        }
    }

    fn passes_through(&self, args: &[V], b: usize) -> bool {
        args.get(1).is_some_and(|&v| self.at_raw(v, b) <= Level::Wave)
    }

    fn find_vary(&mut self, m: &Module) {
        for k in 0..self.order.len() {
            let b = self.order[k];
            for &i in &m.blocks[b].phis {
                self.vary[i as usize] = self.innermost[b];
            }
            for &i in &m.blocks[b].body {
                let vary = if self.steady(m, i, b) {
                    let mut deepest = None;
                    for_each_operand(&m.insts[i as usize].op, |v| {
                        if let V::Inst(o) = v {
                            let o = o as usize;
                            let c = if self.owner[o] == usize::MAX {
                                self.innermost[b]
                            } else {
                                self.lift(self.vary[o], b)
                            };
                            if self.depth(c) > self.depth(deepest) {
                                deepest = c;
                            }
                        }
                    });
                    deepest
                } else {
                    self.innermost[b]
                };
                self.vary[i as usize] = vary;
            }
        }
    }

    fn at_raw(&self, v: V, block: usize) -> Level {
        let V::Inst(k) = v else {
            return Level::Group;
        };
        let k = k as usize;
        let home = self.owner[k];
        if home == usize::MAX {
            return Level::Divergent;
        }
        let mut level = self.def[k];
        if level == Level::Divergent || home == block {
            return level;
        }
        let Some(varies) = self.vary[k] else {
            return level;
        };
        let limit = self.cycles[varies].depth;
        let mut cycle = self.innermost[home];
        while let Some(c) = cycle {
            let cy = &self.cycles[c];
            if cy.member[block] {
                break;
            }
            if cy.depth <= limit {
                level = level.max(self.exit_level[c]);
            }
            cycle = cy.parent;
        }
        level
    }

    fn solve(&mut self, m: &Module) {
        loop {
            self.propagate(m);
            let (joins, exits) = self.forks(m);
            let vary = self.vary.clone();
            self.find_vary(m);
            if joins == self.join_level && exits == self.exit_level && vary == self.vary {
                break;
            }
            self.join_level = joins;
            self.exit_level = exits;
        }
    }

    fn propagate(&mut self, m: &Module) {
        loop {
            let mut changed = false;
            for k in 0..self.order.len() {
                let b = self.order[k];
                let blk = &m.blocks[b];
                for &i in blk.phis.iter().chain(&blk.body) {
                    let level = self.define(m, i, b);
                    if level > self.def[i as usize] {
                        self.def[i as usize] = level;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn define(&self, m: &Module, i: u32, b: usize) -> Level {
        let op = &m.insts[i as usize].op;
        if !self.reducible && (matches!(op, Op::Phi(_)) || !self.steady(m, i, b)) {
            return Level::Divergent;
        }
        let at = |v: V| self.at_raw(v, b);
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Gep(..) => {
                let mut level = Level::Group;
                for_each_operand(op, |v| level = level.max(at(v)));
                level
            }
            Op::Select(c, t, f) => {
                if t == f {
                    at(*t)
                } else if rlf_source(m, *t) == Some(*f) || rlf_source(m, *f) == Some(*t) {
                    at(*t).max(at(*f))
                } else {
                    at(*c).max(at(*t)).max(at(*f))
                }
            }
            Op::Load(p) => {
                if m.is_const_global_ptr(*p) {
                    at(*p)
                } else if matches!(m.types[m.type_of(*p).0 as usize], TypeDef::Ptr(_, 3)) {
                    at(*p).max(Level::Wave)
                } else {
                    Level::Divergent
                }
            }
            Op::Phi(incoming) => self.merge(incoming, b),
            Op::Call(f, args) => self.call(m, *f, args, b),
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Level::Divergent,
        }
    }

    fn merge(&self, incoming: &[(V, usize)], b: usize) -> Level {
        let mut level = Level::Group;
        let mut first = None;
        let mut same = true;
        for &(v, p) in incoming {
            if p >= self.rank.len() || self.rank[p] == usize::MAX {
                continue;
            }
            match first {
                None => first = Some(v),
                Some(f) => same &= f == v,
            }
            level = level.max(self.at_raw(v, b));
        }
        if same {
            level
        } else {
            level.max(self.join_level[b])
        }
    }

    fn call(&self, m: &Module, f: u32, args: &[V], b: usize) -> Level {
        let arg = |k: usize| args.get(k).map_or(Level::Divergent, |&v| self.at_raw(v, b));
        match classify(m, f, args) {
            Class::Pure => args.iter().fold(Level::Group, |l, &v| l.max(self.at_raw(v, b))),
            Class::Uniform => Level::Group,
            Class::Ballot => Level::Wave,
            Class::Copy => arg(1).min(Level::Wave),
            Class::LaneAt => {
                let value = arg(1);
                if value <= Level::Wave {
                    value
                } else if arg(2) <= Level::Wave {
                    Level::Wave
                } else {
                    Level::Divergent
                }
            }
            Class::Reduce if matches!(lane_op(m, args), Some(2 | 3)) => arg(1).min(Level::Wave),
            Class::Bits if matches!(lane_op(m, args), Some(0 | 1)) => arg(1).min(Level::Wave),
            Class::Reduce | Class::Bits => Level::Wave,
            Class::RawLoad => {
                let Some(&handle) = args.get(1) else {
                    return Level::Divergent;
                };
                let addr = args
                    .iter()
                    .skip(1)
                    .fold(Level::Group, |l, &v| l.max(self.at_raw(v, b)));
                if self.store_free || self.table_load(m, args) {
                    addr
                } else if m.is_uav_handle(handle) {
                    Level::Divergent
                } else {
                    addr.max(Level::Wave)
                }
            }
            Class::Varying => Level::Divergent,
        }
    }

    fn forks(&mut self, m: &Module) -> (Vec<Level>, Vec<Level>) {
        let mut joins = self.join_level.clone();
        let mut exits = self.exit_level.clone();
        if !self.reducible {
            return (joins, exits);
        }
        for k in 0..self.order.len() {
            let d = self.order[k];
            let Some(Term::CondBr(c, t, f)) = m.blocks[d].term else {
                continue;
            };
            if t == f {
                continue;
            }
            let level = self.at_raw(c, d);
            if level == Level::Group {
                continue;
            }
            let spread = self.spread_of(m, Fork::Branch(d));
            raise(spread, level, &mut joins, &mut exits);
        }
        let mut deepest_first: Vec<usize> = (0..self.cycles.len()).collect();
        deepest_first.sort_by_key(|&c| std::cmp::Reverse(self.cycles[c].depth));
        for c in deepest_first {
            let level = exits[c];
            if level == Level::Group {
                continue;
            }
            let spread = self.spread_of(m, Fork::Exit(c));
            raise(spread, level, &mut joins, &mut exits);
        }
        (joins, exits)
    }

    fn spread_of(&mut self, m: &Module, fork: Fork) -> &Spread {
        if !self.spreads.contains_key(&fork) {
            let spread = self.spread(m, fork);
            self.spreads.insert(fork, spread);
        }
        &self.spreads[&fork]
    }

    fn spread(&self, m: &Module, fork: Fork) -> Spread {
        let n = m.blocks.len();
        let (starts, mut candidate) = match fork {
            Fork::Branch(d) => {
                let Some(Term::CondBr(_, t, f)) = m.blocks[d].term else {
                    return Spread::default();
                };
                (vec![(d, t), (d, f)], self.innermost[d])
            }
            Fork::Exit(c) => (self.cycles[c].exits.clone(), self.cycles[c].parent),
        };
        let none = u32::MAX;
        let mut label = vec![none; n];
        let mut into: HashMap<usize, Vec<u32>> = HashMap::default();
        let mut low = usize::MAX;
        for (k, &(s, x)) in starts.iter().enumerate() {
            low = low.min(self.rank[s]);
            if self.rank[x] > self.rank[s] {
                into.entry(x).or_default().push((n + k) as u32);
            }
        }
        let mut out = Spread::default();
        if low == usize::MAX {
            return out;
        }
        for &b in &self.order[low + 1..] {
            let mut first = none;
            let mut multi = false;
            let mut see = |l: u32| {
                if first == none {
                    first = l;
                } else if first != l {
                    multi = true;
                }
            };
            if let Some(labels) = into.get(&b) {
                labels.iter().for_each(|&l| see(l));
            }
            for &p in &self.preds[b] {
                if self.rank[p] < self.rank[b] && label[p] != none {
                    see(label[p]);
                }
            }
            if multi {
                label[b] = b as u32;
                out.joins.push(b);
            } else {
                label[b] = first;
            }
        }
        while let Some(c) = candidate {
            let cy = &self.cycles[c];
            let mut stay: Vec<u32> = cy
                .latches
                .iter()
                .map(|&t| label[t])
                .filter(|&l| l != none)
                .collect();
            let mut leave: Vec<u32> = cy
                .exits
                .iter()
                .map(|&(u, _)| label[u])
                .chain(cy.rets.iter().map(|&r| label[r]))
                .filter(|&l| l != none)
                .collect();
            for (k, &(s, x)) in starts.iter().enumerate() {
                if !cy.member[s] {
                    continue;
                }
                if x == cy.header {
                    stay.push((n + k) as u32);
                } else if !cy.member[x] {
                    leave.push((n + k) as u32);
                }
            }
            stay.sort_unstable();
            stay.dedup();
            leave.sort_unstable();
            leave.dedup();
            let mut all = stay.clone();
            all.extend_from_slice(&leave);
            all.sort_unstable();
            all.dedup();
            if !stay.is_empty() && !leave.is_empty() && all.len() >= 2 {
                out.cycles.push(c);
            }
            if stay.len() >= 2 {
                out.headers.push(cy.header);
            }
            candidate = cy.parent;
        }
        out
    }

    fn collect_uses(&mut self, m: &Module) {
        let mut uses = self.def.clone();
        for &b in &self.order {
            let blk = &m.blocks[b];
            let mut note = |v: V| {
                if let V::Inst(k) = v {
                    let level = self.at_raw(v, b);
                    let slot = &mut uses[k as usize];
                    *slot = (*slot).max(level);
                }
            };
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&m.insts[i as usize].op, &mut note);
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                note(c);
            }
        }
        self.uses = uses;
    }

    fn map(&self, level: Level) -> Level {
        if self.scope.wave_is_group && level == Level::Wave {
            Level::Group
        } else {
            level
        }
    }

    pub(super) fn reducible(&self) -> bool {
        self.reducible
    }

    pub(super) fn reached(&self, v: V) -> bool {
        match v {
            V::Inst(k) => self.owner.get(k as usize).is_some_and(|&b| b != usize::MAX),
            _ => true,
        }
    }

    pub(super) fn defined_level(&self, v: V) -> Level {
        match v {
            V::Inst(_) if !self.reached(v) => Level::Divergent,
            V::Inst(k) => self.map(self.def[k as usize]),
            _ => Level::Group,
        }
    }

    pub(super) fn at(&self, v: V, block: usize) -> Level {
        if block >= self.rank.len() {
            return Level::Divergent;
        }
        self.map(self.at_raw(v, block))
    }

    pub(super) fn level(&self, v: V) -> Level {
        match v {
            V::Inst(_) if !self.reached(v) => Level::Divergent,
            V::Inst(k) => self.map(self.uses[k as usize]),
            _ => Level::Group,
        }
    }

    pub(super) fn is_group(&self, v: V) -> bool {
        self.level(v) == Level::Group
    }

    pub(super) fn is_wave(&self, v: V) -> bool {
        self.level(v) <= Level::Wave
    }

    pub(super) fn is_group_at(&self, v: V, block: usize) -> bool {
        self.at(v, block) == Level::Group
    }

    pub(super) fn is_wave_at(&self, v: V, block: usize) -> bool {
        self.at(v, block) <= Level::Wave
    }

    fn holds_at(&self, value: V, block: usize, level: Level) -> bool {
        !matches!(value, V::Inst(_)) || (self.reached(value) && self.at(value, block) <= level)
    }

    pub(super) fn resolves_at(&self, repl: &[Option<V>], v: V, block: usize, level: Level) -> bool {
        let value = resolve(repl, v);
        let mut link = v;
        while let V::Inst(id) = link
            && let Some(next) = repl[id as usize]
        {
            let home = self.owner[id as usize];
            if home != usize::MAX && !self.holds_at(value, home, Level::Wave) {
                return false;
            }
            link = next;
        }
        self.holds_at(value, block, level)
    }

    pub(super) fn keep_uniform_substitutions(&self, repl: &mut [Option<V>], substituted: &[u32]) {
        loop {
            let mut dropped = false;
            for &id in substituted {
                let home = self.owner[id as usize];
                if repl[id as usize].is_none() || home == usize::MAX {
                    continue;
                }
                let value = resolve(repl, V::Inst(id));
                if !self.holds_at(value, home, Level::Wave) {
                    repl[id as usize] = None;
                    dropped = true;
                }
            }
            if !dropped {
                break;
            }
        }
    }

    fn header_exit(&self, block: usize) -> Option<Level> {
        let c = self.innermost.get(block).copied().flatten()?;
        (self.cycles[c].header == block).then(|| self.exit_level[c])
    }
}

fn raise(spread: &Spread, level: Level, joins: &mut [Level], exits: &mut [Level]) {
    for &b in spread.joins.iter().chain(&spread.headers) {
        joins[b] = joins[b].max(level);
    }
    for &c in &spread.cycles {
        exits[c] = exits[c].max(level);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, Ty, pred, uniformity};
    use super::*;

    fn module() -> Module {
        let mut m = Module::default();
        let void = m.void();
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        m.function("main", fty, None, true);
        m
    }

    fn dx(m: &mut Module, b: usize, name: &str, ret: Ty, opcode: u32, args: &[V]) -> V {
        let i32t = m.int(32);
        let mut params = vec![i32t];
        params.extend(args.iter().map(|&a| m.type_of(a)));
        let fty = m.func_ty(ret, params);
        let f = m.function(name, fty, Some(Attr::ReadNone), false);
        let mut all = vec![m.i32(opcode)];
        all.extend_from_slice(args);
        m.call(b, f, all)
    }

    fn thread(m: &mut Module, b: usize) -> V {
        let i32t = m.int(32);
        let zero = m.i32(0);
        dx(m, b, "dx.op.threadId.i32", i32t, 93, &[zero])
    }

    fn group(m: &mut Module, b: usize) -> V {
        let i32t = m.int(32);
        let zero = m.i32(0);
        dx(m, b, "dx.op.groupId.i32", i32t, 94, &[zero])
    }

    fn first_lane(m: &mut Module, b: usize, v: V) -> V {
        let i32t = m.int(32);
        dx(m, b, "dx.op.waveReadLaneFirst.i32", i32t, 118, &[v])
    }

    fn analyse(m: &Module) -> UniformAnalysis {
        UniformAnalysis::new(m, Scope::tables())
    }

    struct Counted {
        m: Module,
        counter: V,
        exit: usize,
        latch: usize,
        bound: V,
    }

    /// entry -> header (counter phi, compare) -> latch (counter + step) -> header; header -> exit.
    fn counted_loop(divergent_exit: bool, divergent_step: bool) -> Counted {
        let mut m = module();
        let i32t = m.int(32);
        let entry = m.new_block();
        let header = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        let n = group(&mut m, entry);
        let tid = thread(&mut m, entry);
        m.terminate(entry, Term::Br(header));
        let counter = m.phi(header, i32t);
        let bound = if divergent_exit { tid } else { n };
        let c = m.cmp(header, pred::IULT, counter, bound);
        m.terminate(header, Term::CondBr(c, latch, exit));
        let step = if divergent_step { tid } else { m.i32(1) };
        let next = m.bin(latch, Bin::Add, counter, step);
        m.terminate(latch, Term::Br(header));
        m.terminate(exit, Term::Ret);
        let zero = m.i32(0);
        m.set_phi(counter, vec![(zero, entry), (next, latch)]);
        Counted { m, counter, exit, latch, bound }
    }

    #[test]
    fn loop_carried_uniform_counter() {
        let uniform = counted_loop(false, false);
        let ua = analyse(&uniform.m);
        assert_eq!(ua.defined_level(uniform.counter), Level::Group);
        assert_eq!(ua.level(uniform.counter), Level::Group);
        assert_eq!(ua.level(uniform.bound), Level::Group);
        assert!(ua.is_group(uniform.counter));

        let divergent_exit = counted_loop(true, false);
        let ua = analyse(&divergent_exit.m);
        assert_eq!(ua.defined_level(divergent_exit.counter), Level::Group);
        assert_eq!(ua.at(divergent_exit.counter, divergent_exit.latch), Level::Group);

        let stepped = counted_loop(false, true);
        let ua = analyse(&stepped.m);
        assert_eq!(ua.defined_level(stepped.counter), Level::Divergent);
    }

    fn diamond(cond: impl FnOnce(&mut Module, usize) -> V) -> (Module, V, V, V) {
        let mut m = module();
        let i32t = m.int(32);
        let entry = m.new_block();
        let left = m.new_block();
        let right = m.new_block();
        let join = m.new_block();
        let g = group(&mut m, entry);
        let c = cond(&mut m, entry);
        m.terminate(entry, Term::CondBr(c, left, right));
        m.terminate(left, Term::Br(join));
        m.terminate(right, Term::Br(join));
        let picked = m.phi(join, i32t);
        let same = m.phi(join, i32t);
        let one = m.i32(1);
        let two = m.i32(2);
        m.set_phi(picked, vec![(one, left), (two, right)]);
        m.set_phi(same, vec![(g, left), (g, right)]);
        m.terminate(join, Term::Ret);
        (m, picked, same, c)
    }

    #[test]
    fn divergent_branch_phi() {
        let (m, picked, same, _) = diamond(|m, b| {
            let tid = thread(m, b);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, tid, zero)
        });
        let ua = analyse(&m);
        assert_eq!(ua.defined_level(picked), Level::Divergent);
        assert_eq!(ua.defined_level(same), Level::Group);

        let (m, picked, _, c) = diamond(|m, b| {
            let tid = thread(m, b);
            let first = first_lane(m, b, tid);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, first, zero)
        });
        let ua = analyse(&m);
        assert_eq!(ua.defined_level(c), Level::Wave);
        assert_eq!(ua.defined_level(picked), Level::Wave);

        let (m, picked, same, _) = diamond(|m, b| {
            let g = group(m, b);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, g, zero)
        });
        let ua = analyse(&m);
        assert_eq!(ua.defined_level(picked), Level::Group);
        assert_eq!(ua.defined_level(same), Level::Group);
    }

    #[test]
    fn temporal_divergence_at_loop_exit() {
        for divergent in [true, false] {
            let Counted { mut m, counter, exit, .. } = counted_loop(divergent, false);
            let i32t = m.int(32);
            let header = 1;
            let k = group(&mut m, header);
            let five = m.i32(5);
            let fixed = m.bin(header, Bin::Add, k, five);
            let lcssa = m.phi(exit, i32t);
            m.set_phi(lcssa, vec![(counter, header)]);
            let after = m.bin(exit, Bin::Add, counter, five);
            let kept = m.bin(exit, Bin::Add, fixed, five);
            let ua = analyse(&m);
            let outside = if divergent { Level::Divergent } else { Level::Group };
            assert_eq!(ua.defined_level(counter), Level::Group);
            assert_eq!(ua.at(counter, header), Level::Group);
            assert!(ua.is_group_at(counter, header));
            assert_eq!(ua.at(counter, exit), outside);
            assert_eq!(ua.level(counter), outside);
            assert_eq!(ua.defined_level(lcssa), outside);
            assert_eq!(ua.defined_level(after), outside);
            assert_eq!(ua.defined_level(kept), Level::Group);
            assert_eq!(ua.level(fixed), Level::Group);
        }
    }

    #[test]
    fn wave_op_inside_loop_versus_after_it() {
        for divergent in [true, false] {
            let Counted { mut m, counter, exit, latch, .. } = counted_loop(divergent, false);
            let header = 1;
            let tid = thread(&mut m, header);
            let inside = first_lane(&mut m, header, tid);
            let g = group(&mut m, 0);
            let invariant = first_lane(&mut m, header, g);
            let carried = first_lane(&mut m, header, counter);
            let one = m.i32(1);
            let used = m.bin(latch, Bin::Add, inside, one);
            let after = first_lane(&mut m, exit, tid);
            let mixed = m.bin(exit, Bin::Add, inside, after);
            let ua = analyse(&m);
            let outside = if divergent { Level::Divergent } else { Level::Wave };
            assert_eq!(ua.defined_level(inside), Level::Wave);
            assert_eq!(ua.at(inside, latch), Level::Wave);
            assert_eq!(ua.defined_level(used), Level::Wave);
            assert_eq!(ua.at(inside, exit), outside);
            assert_eq!(ua.defined_level(after), Level::Wave);
            assert_eq!(ua.defined_level(mixed), outside);
            assert_eq!(ua.level(inside), outside);
            assert!(ua.is_wave_at(inside, latch));
            assert_eq!(ua.is_wave(inside), !divergent);
            assert_eq!(ua.defined_level(invariant), Level::Group);
            assert_eq!(ua.at(invariant, exit), Level::Group);
            assert_eq!(ua.defined_level(carried), Level::Group);
            let carried_outside = if divergent { Level::Divergent } else { Level::Group };
            assert_eq!(ua.at(carried, exit), carried_outside);
        }
    }

    fn bind_table(m: &mut Module, b: usize, register: u32) -> V {
        use crate::emit::shader::ROOT_CBV_SPACE;
        let i32t = m.int(32);
        let i8t = m.int(8);
        let handle_ty = m.named_struct("dx.types.Handle", vec![]);
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let lower = m.i32(register);
        let space = m.i32(ROOT_CBV_SPACE);
        let class = m.i8(0);
        let bind = m.aggregate(bind_ty, &[lower, lower, space, class]);
        let zero = m.i32(0);
        let no = m.bool(false);
        let raw = dx(m, b, "dx.op.createHandleFromBinding", handle_ty, 217, &[bind, zero, no]);
        let kind = m.i32(11);
        let props = m.aggregate(props_ty, &[kind, zero]);
        dx(m, b, "dx.op.annotateHandle", handle_ty, 216, &[raw, props])
    }

    fn raw_load(m: &mut Module, b: usize, handle: V, index: V) -> V {
        let i32t = m.int(32);
        let undef = m.undef(i32t);
        let mask = m.i8(1);
        let align = m.i32(4);
        let ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        dx(m, b, "dx.op.rawBufferLoad.i32", ret, 139, &[handle, index, undef, mask, align])
    }

    fn raw_store(m: &mut Module, b: usize, handle: V, index: V, load: V) {
        let i32t = m.int(32);
        let void = m.void();
        let undef = m.undef(i32t);
        let word = m.extract(b, load, 0);
        dx(m, b, "dx.op.rawBufferStore.i32", void, 140, &[handle, index, undef, word]);
    }

    fn table_module(register: u32) -> (Module, V) {
        let mut m = module();
        let b = m.new_block();
        let handle = bind_table(&mut m, b, register);
        let index = group(&mut m, b);
        let load = raw_load(&mut m, b, handle, index);
        raw_store(&mut m, b, handle, index, load);
        m.terminate(b, Term::Ret);
        (m, load)
    }

    #[test]
    fn slot_table_load_follows_the_scopes_table_flag() {
        use crate::emit::shader::SLOT_TABLES;
        let (m, load) = table_module(u32::from(SLOT_TABLES));
        let memo = || vec![None; m.insts.len()];
        assert!(!uniformity::uniform(&m, load, &mut memo(), 16, false));
        assert!(uniformity::uniform(&m, load, &mut memo(), 16, true));
        assert_eq!(UniformAnalysis::new(&m, Scope::plain()).defined_level(load), Level::Wave);
        assert_eq!(analyse(&m).defined_level(load), Level::Group);

        // Any other register of that space is no table: a wave-level read either way.
        let (m, load) = table_module(u32::from(SLOT_TABLES) + 7);
        for scope in [Scope::plain(), Scope::tables()] {
            assert_eq!(UniformAnalysis::new(&m, scope).defined_level(load), Level::Wave);
        }
    }

    #[test]
    fn table_load_stays_steady_across_a_divergent_exit_without_trusting_tables() {
        use crate::emit::shader::SLOT_TABLES;
        for (register, outside) in [(u32::from(SLOT_TABLES), Level::Wave), (u32::from(SLOT_TABLES) + 7, Level::Divergent)] {
            let Counted { mut m, exit, .. } = counted_loop(true, false);
            let header = 1;
            let handle = bind_table(&mut m, 0, register);
            let index = group(&mut m, 0);
            let load = raw_load(&mut m, header, handle, index);
            raw_store(&mut m, exit, handle, index, load);
            let ua = UniformAnalysis::new(&m, Scope::plain());
            assert_eq!(ua.defined_level(load), Level::Wave);
            assert_eq!(ua.at(load, exit), outside);
        }
    }

    #[test]
    fn single_wave_group_maps_wave_to_group() {
        let mut m = module();
        let b = m.new_block();
        let tid = thread(&mut m, b);
        let first = first_lane(&mut m, b, tid);
        m.terminate(b, Term::Ret);
        let narrow = Scope { host_tables: true, wave_is_group: true };
        assert_eq!(UniformAnalysis::new(&m, narrow).level(first), Level::Group);
        assert_eq!(analyse(&m).level(first), Level::Wave);
        assert_eq!(UniformAnalysis::new(&m, narrow).level(tid), Level::Divergent);
    }

    #[test]
    fn select_between_value_and_its_first_lane() {
        let mut m = module();
        let b = m.new_block();
        let tid = thread(&mut m, b);
        let g = group(&mut m, b);
        let zero = m.i32(0);
        let c = m.cmp(b, pred::EQ, tid, zero);
        let g_first = first_lane(&mut m, b, g);
        let kept = m.select(b, c, g, g_first);
        let t_first = first_lane(&mut m, b, tid);
        let mixed = m.select(b, c, tid, t_first);
        let plain = m.select(b, c, g, zero);
        m.terminate(b, Term::Ret);
        let ua = analyse(&m);
        assert_eq!(ua.level(kept), Level::Group);
        assert_eq!(ua.level(mixed), Level::Divergent);
        assert_eq!(ua.level(plain), Level::Divergent);
    }

    #[test]
    fn irreducible_cycles_fall_back_to_divergent_phis() {
        let mut m = module();
        let i32t = m.int(32);
        let entry = m.new_block();
        let a = m.new_block();
        let b = m.new_block();
        let exit = m.new_block();
        let g = group(&mut m, entry);
        let zero = m.i32(0);
        let c = m.cmp(entry, pred::EQ, g, zero);
        m.terminate(entry, Term::CondBr(c, a, b));
        let p = m.phi(a, i32t);
        m.terminate(a, Term::CondBr(c, b, exit));
        m.terminate(b, Term::Br(a));
        m.set_phi(p, vec![(zero, entry), (g, b)]);
        let sum = m.bin(exit, Bin::Add, g, g);
        m.terminate(exit, Term::Ret);
        let ua = analyse(&m);
        assert!(!ua.reducible());
        assert_eq!(ua.level(p), Level::Divergent);
        assert_eq!(ua.level(sum), Level::Group);
    }

    fn context(compute: bool, threads: Option<[u32; 3]>, wave_size: Option<u32>, host_wave: u32) -> OptContext {
        // AMD and NVIDIA hosts: waves of at least 32.
        OptContext { is_compute: compute, threads, wave_size, host_wave, host_min_wave: host_wave.min(32) }
    }

    /// Whether a wave is the whole group, for a compute group of `x * y * z` threads.
    fn fits(threads: [u32; 3], wave_size: Option<u32>, host_wave: u32) -> bool {
        Scope::of_context(&context(true, Some(threads), wave_size, host_wave)).wave_is_group
    }

    #[test]
    fn a_wave_is_the_group_only_where_the_group_fits_the_width_it_runs_at() {
        // 32 threads fit a wave of any width: on NVIDIA (host 32), and on AMD (host 64) whether
        // the shader asks for wave 32, wave 64 or nothing.
        for host in [32, 64] {
            for wave in [None, Some(32), Some(64)] {
                assert!(fits([32, 1, 1], wave, host), "32 threads, wave {wave:?}, host {host}");
                assert!(fits([8, 4, 1], wave, host), "8x4 threads, wave {wave:?}, host {host}");
            }
        }
        // 64 threads: one wave only where the shader requires wave 64 and the host runs it. With no
        // requirement the driver may pick wave 32 (AMD RDNA does), so it is never taken as one wave.
        assert!(fits([64, 1, 1], Some(64), 64));
        assert!(fits([8, 8, 1], Some(64), 64));
        assert!(!fits([64, 1, 1], None, 64));
        assert!(!fits([64, 1, 1], None, 32));
        assert!(!fits([64, 1, 1], Some(32), 64));
        // A host that runs 32 lanes at most (NVIDIA, Intel) runs a wave-64 program in waves of 32.
        assert!(!fits([64, 1, 1], Some(64), 32));
        // The host's width is not known (0): 32 is the floor.
        assert!(fits([32, 1, 1], Some(64), 0));
        assert!(!fits([33, 1, 1], Some(64), 0));
        // 128 threads fit no wave.
        for host in [32, 64] {
            assert!(!fits([128, 1, 1], Some(64), host));
        }
    }

    #[test]
    fn on_intel_arc_a_group_is_one_wave_only_within_its_narrowest_wave() {
        // Arc: `WaveLaneCountMax` 32, `WaveLaneCountMin` 8 or 16. A shader that requires no
        // size may run in waves of 16: 32 threads are then two waves, 16 are one.
        let arc = |threads: u32, wave: Option<u32>, min: u32| {
            let ctx = OptContext {
                is_compute: true,
                threads: Some([threads, 1, 1]),
                wave_size: wave,
                host_wave: 32,
                host_min_wave: min,
            };
            Scope::of_context(&ctx).wave_is_group
        };
        assert!(!arc(32, None, 16));
        assert!(arc(16, None, 16));
        assert!(!arc(16, None, 8));
        // A shader that requires 32 lanes runs in waves of 32 there too.
        assert!(arc(32, Some(32), 16));
        // Host not known: no group is taken as one wave unless the shader requires a size.
        let unknown = OptContext { is_compute: true, threads: Some([32, 1, 1]), ..OptContext::default() };
        assert!(!Scope::of_context(&unknown).wave_is_group);
    }

    #[test]
    fn a_wave_is_never_the_group_for_what_is_not_a_compute_group_or_is_unsized() {
        let scope = |ctx: OptContext| Scope::of_context(&ctx);
        assert!(!scope(context(false, Some([32, 1, 1]), Some(32), 64)).wave_is_group);
        assert!(!scope(context(true, None, Some(32), 64)).wave_is_group);
        assert!(!scope(context(true, Some([0, 1, 1]), Some(32), 64)).wave_is_group);
        assert!(!scope(OptContext::default()).wave_is_group);
        // The size cannot overflow into a small one.
        assert!(!scope(context(true, Some([u32::MAX, u32::MAX, 2]), Some(64), 64)).wave_is_group);
        // The host's slot tables are trusted in every shader's scope.
        assert!(scope(OptContext::default()).host_tables);
    }

    #[test]
    fn what_the_analysis_says_of_a_group_does_not_depend_on_the_width_but_on_the_scope() {
        // The same module: a lane's first-lane read is wave-uniform in general, group-uniform
        // where a wave is the group (32 threads anywhere; 64 where the shader runs wave 64).
        let mut m = module();
        let b = m.new_block();
        let tid = thread(&mut m, b);
        let first = first_lane(&mut m, b, tid);
        m.terminate(b, Term::Ret);
        let level = |threads: [u32; 3], wave_size: Option<u32>, host: u32| {
            let ctx = context(true, Some(threads), wave_size, host);
            UniformAnalysis::new(&m, Scope::of_context(&ctx)).level(first)
        };
        assert_eq!(level([32, 1, 1], None, 32), Level::Group);
        assert_eq!(level([32, 1, 1], None, 64), Level::Group);
        assert_eq!(level([64, 1, 1], Some(64), 64), Level::Group);
        assert_eq!(level([64, 1, 1], None, 64), Level::Wave);
        assert_eq!(level([64, 1, 1], Some(64), 32), Level::Wave);
        // A thread id is divergent at every width.
        for host in [32, 64] {
            let ctx = context(true, Some([32, 1, 1]), Some(32), host);
            assert_eq!(UniformAnalysis::new(&m, Scope::of_context(&ctx)).level(tid), Level::Divergent);
        }
    }

    #[test]
    fn the_analysis_is_deterministic_and_the_scope_matters() {
        let Counted { m, .. } = counted_loop(false, false);
        assert!(UniformAnalysis::new(&m, Scope::tables()) == UniformAnalysis::new(&m, Scope::tables()));
        let (m, _) = table_module(u32::from(crate::emit::shader::SLOT_TABLES));
        assert!(UniformAnalysis::new(&m, Scope::tables()) != UniformAnalysis::new(&m, Scope::plain()));
    }

    #[test]
    fn the_self_check_accepts_the_test_modules() {
        for (divergent_exit, divergent_step) in [(false, false), (true, false), (false, true)] {
            assert_eq!(counted_loop(divergent_exit, divergent_step).m.check_uniformity(), Ok(()));
        }
        let (m, ..) = diamond(|m, b| {
            let tid = thread(m, b);
            let zero = m.i32(0);
            m.cmp(b, pred::EQ, tid, zero)
        });
        assert_eq!(m.check_uniformity(), Ok(()));
        let (m, _) = table_module(u32::from(crate::emit::shader::SLOT_TABLES));
        assert_eq!(m.check_uniformity(), Ok(()));
    }

    #[test]
    fn the_self_check_refuses_a_wrong_answer() {
        let mut m = module();
        let b = m.new_block();
        let tid = thread(&mut m, b);
        let g = group(&mut m, b);
        let sum = m.bin(b, Bin::Add, tid, g);
        m.terminate(b, Term::Ret);
        let (V::Inst(t), V::Inst(s)) = (tid, sum) else { unreachable!() };
        let right = UniformAnalysis::new(&m, Scope::tables());
        assert_eq!(m.check_analysis(&right), Ok(()));
        // A thread id taken for group-uniform.
        let mut wrong = UniformAnalysis::new(&m, Scope::tables());
        wrong.def[t as usize] = Level::Group;
        assert!(m.check_analysis(&wrong).unwrap_err().contains("thread or lane id"));
        // A sum taken for less varying than its divergent operand.
        let mut wrong = UniformAnalysis::new(&m, Scope::tables());
        wrong.def[s as usize] = Level::Group;
        assert!(m.check_analysis(&wrong).unwrap_err().contains("less varying than an operand"));
        // A value defined at a level its own uses do not reach.
        let mut wrong = UniformAnalysis::new(&m, Scope::tables());
        wrong.uses[s as usize] = Level::Group;
        assert!(m.check_analysis(&wrong).unwrap_err().contains("higher level than its uses"));
    }

    #[test]
    fn a_substitution_is_kept_only_where_the_new_value_is_as_uniform() {
        let mut m = module();
        let b = m.new_block();
        let g = group(&mut m, b);
        let tid = thread(&mut m, b);
        let one = m.i32(1);
        let a = m.bin(b, Bin::Add, g, one);
        let c = m.bin(b, Bin::Add, g, g);
        m.terminate(b, Term::Ret);
        let ua = analyse(&m);
        let (V::Inst(ia), V::Inst(ic)) = (a, c) else { unreachable!() };
        let n = m.insts.len();
        // a -> g (uniform) holds; c -> tid (divergent) does not.
        let mut repl: Vec<Option<V>> = vec![None; n];
        repl[ia as usize] = Some(g);
        repl[ic as usize] = Some(tid);
        assert!(ua.resolves_at(&repl, a, b, Level::Group));
        assert!(!ua.resolves_at(&repl, c, b, Level::Wave));
        ua.keep_uniform_substitutions(&mut repl, &[ia, ic]);
        assert_eq!(repl[ia as usize], Some(g));
        assert_eq!(repl[ic as usize], None);
    }

    #[test]
    fn a_loop_header_says_how_uniformly_the_loop_exits() {
        for divergent in [false, true] {
            let c = counted_loop(divergent, false);
            let ua = analyse(&c.m);
            let level = if divergent { Level::Divergent } else { Level::Group };
            assert_eq!(ua.header_exit(1), Some(level), "divergent exit: {divergent}");
            assert_eq!(ua.header_exit(0), None);
            assert_eq!(ua.header_exit(2), None);
        }
    }

    #[test]
    fn uniform_is_true_of_group_ids_and_arithmetic_on_them_and_false_of_lane_values() {
        let mut m = module();
        let b = m.new_block();
        let g = group(&mut m, b);
        let tid = thread(&mut m, b);
        let one = m.i32(1);
        let sum = m.bin(b, Bin::Add, g, one);
        let mixed = m.bin(b, Bin::Add, g, tid);
        let i32t = m.int(32);
        let undef = m.undef(i32t);
        m.terminate(b, Term::Ret);
        let mut memo = vec![None; m.insts.len()];
        assert!(uniformity::uniform(&m, g, &mut memo, 16, false));
        assert!(uniformity::uniform(&m, sum, &mut memo, 16, false));
        assert!(uniformity::uniform(&m, one, &mut memo, 16, false));
        assert!(!uniformity::uniform(&m, tid, &mut memo, 16, false));
        assert!(!uniformity::uniform(&m, mixed, &mut memo, 16, false));
        assert!(!uniformity::uniform(&m, undef, &mut memo, 16, false));
        // No depth left: nothing is proved.
        assert!(!uniformity::uniform(&m, sum, &mut vec![None; m.insts.len()], 0, false));
    }

    #[test]
    fn control_finds_the_loop_and_proves_a_uniform_counter() {
        let uniform = counted_loop(false, false);
        let control = uniformity::Control::new(&uniform.m);
        assert_eq!(control.loops.len(), 1);
        assert_eq!((control.loops[0].header, control.loops[0].entry), (1, 0));
        let mut body: Vec<usize> = control.loops[0].body.iter().copied().collect();
        body.sort_unstable();
        assert_eq!(body, [1, 2]);
        let V::Inst(counter) = uniform.counter else { unreachable!() };
        assert_eq!(control.uniform_phis(&uniform.m, false)[counter as usize], Some(true));
        // A varying exit or a varying step desynchronises the lanes' counters.
        for (divergent_exit, divergent_step) in [(true, false), (false, true)] {
            let c = counted_loop(divergent_exit, divergent_step);
            let control = uniformity::Control::new(&c.m);
            let V::Inst(counter) = c.counter else { unreachable!() };
            assert_eq!(control.uniform_phis(&c.m, false)[counter as usize], None);
        }
    }

    #[test]
    fn control_knows_which_iteration_a_wave_value_is_seen_in() {
        let c = counted_loop(false, false);
        let control = uniformity::Control::new(&c.m);
        // (blocks: 0 entry, 1 header, 2 latch, 3 exit)
        assert!(control.same_iteration(1, 2));
        assert!(control.same_iteration(2, 2));
        assert!(!control.same_iteration(1, 3), "a value from inside the loop, read after it");
        assert!(control.same_iteration(0, 3), "a value from before the loop is the same everywhere");
        assert!(control.dominates(0, 3) && control.dominates(1, 2) && !control.dominates(2, 1));
        // A phi of the header is available in the loop and after it (the header dominates both).
        assert!(control.available(c.counter, 2) && control.available(c.counter, 3));
        assert!(control.available(c.bound, 3));
        assert_eq!((c.latch, c.exit), (2, 3));
    }
}
