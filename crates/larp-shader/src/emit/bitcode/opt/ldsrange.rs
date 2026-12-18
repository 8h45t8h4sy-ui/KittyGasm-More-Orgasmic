//! [`super::LDSRANGE`]: integer range proofs fold unsigned compares and `umin`/`umax` clamps
//! whose outcome every value in range gives, as the bounds checks of LDS indices made of thread
//! and lane indices (KittyGasm v0.6.3 `d2.rs`, D2-2). Exact: an instruction is replaced
//! only by the value it has for every input.
//!
//! Ranges come from constants, the group size (`flattenedThreadIdInGroup`, `threadIdInGroup`),
//! the lane index (below the wave's width), `countbits` and the arithmetic over them, refined by
//! the branch conditions that dominate a block. Each rule checks for overflow and wrap; a
//! loop-carried phi is full width. The wave width enters only as an upper bound: the width the
//! shader requires (`WaveSize`), else the host's widest, else 128 (a tool run with no GPU), never
//! KittyGasm's 32 where the host is unknown.

use std::collections::HashMap;

use super::*;

// DXIL opcodes the ranges read.
const DXOP_COUNTBITS: u64 = 31;
const DXOP_UMAX: u64 = 39;
const DXOP_UMIN: u64 = 40;
const DXOP_THREAD_ID_IN_GROUP: u64 = 95;
const DXOP_FLATTENED_TID: u64 = 96;
const DXOP_WAVE_LANE_INDEX: u64 = 111;

impl Module {
    pub(super) fn dx_name(&self, f: u32) -> &str {
        let name = self.funcs.get(f as usize).map_or("", |func| func.name.as_str());
        name.strip_prefix("dx.op.").unwrap_or(name)
    }

    pub(super) fn call_opcode(&self, args: &[V]) -> Option<u64> {
        self.int_k(*args.first()?).map(|(_, k)| k)
    }

    /// Removes the instructions replaced in `repl`, and rewrites every remaining operand and
    /// branch condition.
    pub(super) fn apply_range_rewrites(&mut self, repl: &[Option<V>]) {
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            blk.body.retain(|&i| repl[i as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(repl, v));
            }
        }
    }

    pub(super) fn pass_ldsrange(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let n_insts = self.insts.len();
        let mut repl: Vec<Option<V>> = vec![None; n_insts];
        let mut changed = false;

        let ctx = self.opt_ctx;
        let threads = ctx.threads;
        // A lane index is below the wave's width: the width the shader requires, else the
        // host's widest (64 on AMD: true of wave32 and wave64 alike), else 128, the most
        // D3D12 allows, where the host is not known.
        let max_wave = u64::from(ctx.wave_size.unwrap_or(if ctx.host_wave == 0 { 128 } else { ctx.host_wave }).max(1));

        // Scoped ranges for SSA instructions during dominator-tree walk.
        let mut ranges: HashMap<V, URange> = HashMap::default();
        let yes = self.bool(true);
        let no = self.bool(false);

        enum Step {
            Enter(usize),
            Leave(Vec<(V, Option<URange>)>),
        }
        let mut steps = vec![Step::Enter(0)];

        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(undo) => {
                    for (v, old) in undo.into_iter().rev() {
                        match old {
                            Some(r) => {
                                ranges.insert(v, r);
                            }
                            None => {
                                ranges.remove(&v);
                            }
                        }
                    }
                    continue;
                }
            };

            let mut undo: Vec<(V, Option<URange>)> = Vec::new();

            // Dominator branch-condition refinement: single predecessor with CondBr.
            if let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.refine_from_cond(c, b == t, &mut ranges, &mut undo, 4);
            }

            let mut set_range = |ranges: &mut HashMap<V, URange>, v: V, r: URange| {
                let prev = ranges.insert(v, r);
                undo.push((v, prev));
            };

            // Phis: union incoming ranges when all incoming values already have
            // known ranges (acyclic joins); loop phis stay full-width unless
            // refined by a dominating guard.
            let phis = self.blocks[b].phis.clone();
            for p in phis {
                let Some(bits) = self.int_bits(self.insts[p as usize].ty) else {
                    continue;
                };
                let Op::Phi(inc) = &self.insts[p as usize].op else {
                    continue;
                };
                let mut acc: Option<URange> = None;
                let mut all_known = !inc.is_empty();
                for &(v, _) in inc {
                    let v = resolve(&repl, v);
                    if let Some(r) = self.range_of(v, &ranges) {
                        acc = Some(match acc {
                            None => r,
                            Some(a) => a.union(r),
                        });
                    } else {
                        all_known = false;
                        break;
                    }
                }
                let r = if all_known {
                    acc.unwrap_or_else(|| URange::full(bits))
                } else {
                    URange::full(bits)
                };
                set_range(&mut ranges, V::Inst(p), r);
            }

            let body = self.blocks[b].body.clone();
            for i in body {
                let inst_ty = self.insts[i as usize].ty;
                let op = self.insts[i as usize].op.clone();
                match op {
                    Op::Cmp(p, a, b_val) if (pred::EQ..=pred::IULE).contains(&p) => {
                        let (a, b_val) = (resolve(&repl, a), resolve(&repl, b_val));
                        if let (Some(ra), Some(rb)) =
                            (self.range_of(a, &ranges), self.range_of(b_val, &ranges))
                            && let Some(holds) = eval_ucmp_range(p, ra, rb)
                        {
                            repl[i as usize] = Some(if holds { yes } else { no });
                            changed = true;
                            continue;
                        }
                    }
                    Op::Call(f, ref args) if self.dx_name(f) == "binary.i32" && args.len() == 3 => {
                        let opcode = self.call_opcode(args);
                        let a = resolve(&repl, args[1]);
                        let b_val = resolve(&repl, args[2]);
                        if let (Some(ra), Some(rb)) =
                            (self.range_of(a, &ranges), self.range_of(b_val, &ranges))
                        {
                            if opcode == Some(DXOP_UMIN) {
                                if ra.hi <= rb.lo {
                                    repl[i as usize] = Some(a);
                                    changed = true;
                                    continue;
                                }
                                if rb.hi <= ra.lo {
                                    repl[i as usize] = Some(b_val);
                                    changed = true;
                                    continue;
                                }
                            } else if opcode == Some(DXOP_UMAX) {
                                if ra.lo >= rb.hi {
                                    repl[i as usize] = Some(a);
                                    changed = true;
                                    continue;
                                }
                                if rb.lo >= ra.hi {
                                    repl[i as usize] = Some(b_val);
                                    changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                    _ => {}
                }

                if let Some(bits) = self.int_bits(inst_ty) {
                    let r = self.compute_inst_range(i, bits, &repl, &ranges, threads, max_wave);
                    set_range(&mut ranges, V::Inst(i), r);
                }
            }

            steps.push(Step::Leave(undo));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }

        if changed {
            self.apply_range_rewrites(&repl);
        }
        changed
    }

    fn range_of(&self, v: V, ranges: &HashMap<V, URange>) -> Option<URange> {
        if let Some((bits, k)) = self.int_k(v) {
            return Some(URange::constant(bits, k));
        }
        ranges.get(&v).copied()
    }

    fn refine_from_cond(
        &self,
        cond: V,
        holds: bool,
        ranges: &mut HashMap<V, URange>,
        undo: &mut Vec<(V, Option<URange>)>,
        depth: u32,
    ) {
        if depth == 0 {
            return;
        }
        let V::Inst(i) = cond else { return };
        match self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) if holds => {
                self.refine_from_cond(a, true, ranges, undo, depth - 1);
                self.refine_from_cond(b, true, ranges, undo, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !holds => {
                self.refine_from_cond(a, false, ranges, undo, depth - 1);
                self.refine_from_cond(b, false, ranges, undo, depth - 1);
            }
            Op::Cmp(p, a, b) if (pred::EQ..=pred::IULE).contains(&p) => {
                let eff_p = if holds { p } else { invert_ucmp(p) };
                let (var, k_bits, k, pred_eff) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((bits, k))) => (a, bits, k, eff_p),
                    (Some((bits, k)), None) => (b, bits, k, swap_ucmp(eff_p)),
                    _ => return,
                };
                let cur = self
                    .range_of(var, ranges)
                    .unwrap_or_else(|| URange::full(k_bits));
                let refined = match pred_eff {
                    pred::IULT if k > 0 => cur.intersect(URange::interval(k_bits, 0, k - 1)),
                    pred::IULE => cur.intersect(URange::interval(k_bits, 0, k)),
                    pred::IUGE => cur.intersect(URange::interval(k_bits, k, mask(k_bits))),
                    pred::IUGT if k < mask(k_bits) => {
                        cur.intersect(URange::interval(k_bits, k + 1, mask(k_bits)))
                    }
                    pred::EQ => cur.intersect(URange::constant(k_bits, k)),
                    _ => None,
                };
                if let Some(nr) = refined
                    && nr != cur
                {
                    let prev = ranges.insert(var, nr);
                    undo.push((var, prev));
                }
            }
            _ => {}
        }
    }

    fn compute_inst_range(
        &self,
        i: u32,
        bits: u32,
        repl: &[Option<V>],
        ranges: &HashMap<V, URange>,
        threads: Option<[u32; 3]>,
        max_wave: u64,
    ) -> URange {
        let full = URange::full(bits);
        let get = |v: V| -> URange {
            let v = resolve(repl, v);
            self.range_of(v, ranges)
                .unwrap_or_else(|| URange::full(self.int_bits(self.type_of(v)).unwrap_or(bits)))
        };
        let m = mask(bits);
        match &self.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                let (ra, rb) = (get(*a), get(*b));
                match op {
                    Bin::Add => {
                        if u128::from(ra.hi) + u128::from(rb.hi) <= u128::from(m) {
                            URange::interval(bits, ra.lo + rb.lo, ra.hi + rb.hi)
                        } else {
                            full
                        }
                    }
                    Bin::Sub => {
                        if ra.lo >= rb.hi {
                            URange::interval(bits, ra.lo - rb.hi, ra.hi - rb.lo)
                        } else {
                            full
                        }
                    }
                    Bin::Mul => {
                        if u128::from(ra.hi) * u128::from(rb.hi) <= u128::from(m) {
                            URange::interval(bits, ra.lo * rb.lo, ra.hi * rb.hi)
                        } else {
                            full
                        }
                    }
                    Bin::And => {
                        let kz = (ra.known_zeros | rb.known_zeros) & m;
                        let ko = ra.known_ones & rb.known_ones & m;
                        let max_by_bits = m & !kz;
                        let hi = ra.hi.min(rb.hi).min(max_by_bits);
                        let lo = ko.min(hi);
                        URange {
                            bits,
                            lo,
                            hi,
                            known_zeros: kz | known_zeros_from_hi(bits, hi),
                            known_ones: ko,
                        }
                    }
                    Bin::Or => {
                        let pos_a = m & !ra.known_zeros;
                        let pos_b = m & !rb.known_zeros;
                        if (pos_a & pos_b) == 0 {
                            // Disjoint bits: exact sum!
                            URange {
                                bits,
                                lo: ra.lo + rb.lo,
                                hi: (ra.hi + rb.hi).min(m),
                                known_zeros: (ra.known_zeros & rb.known_zeros) & m,
                                known_ones: (ra.known_ones | rb.known_ones) & m,
                            }
                        } else {
                            let kz = (ra.known_zeros & rb.known_zeros) & m;
                            let ko = (ra.known_ones | rb.known_ones) & m;
                            let hi = (m & !kz).min(m);
                            let lo = ra.lo.max(rb.lo).max(ko).min(hi);
                            URange {
                                bits,
                                lo,
                                hi,
                                known_zeros: kz,
                                known_ones: ko,
                            }
                        }
                    }
                    Bin::Shl => {
                        if rb.lo == rb.hi && rb.lo < u64::from(bits) {
                            let s = rb.lo as u32;
                            if (u128::from(ra.hi) << s) <= u128::from(m) {
                                let lo = ra.lo << s;
                                let hi = ra.hi << s;
                                let low_zeros = if s == 0 { 0 } else { (1u64 << s) - 1 };
                                URange {
                                    bits,
                                    lo,
                                    hi,
                                    known_zeros: ((ra.known_zeros << s)
                                        | low_zeros
                                        | known_zeros_from_hi(bits, hi))
                                        & m,
                                    known_ones: (ra.known_ones << s) & m,
                                }
                            } else {
                                let low_zeros = if s == 0 { 0 } else { (1u64 << s) - 1 };
                                URange {
                                    bits,
                                    lo: 0,
                                    hi: m & !low_zeros,
                                    known_zeros: ((ra.known_zeros << s) | low_zeros) & m,
                                    known_ones: (ra.known_ones << s) & m,
                                }
                            }
                        } else {
                            full
                        }
                    }
                    Bin::LShr => {
                        if rb.lo == rb.hi && rb.lo < u64::from(bits) {
                            let s = rb.lo as u32;
                            let lo = ra.lo >> s;
                            let hi = ra.hi >> s;
                            let high_zeros = m & !(m >> s);
                            URange {
                                bits,
                                lo,
                                hi,
                                known_zeros: ((ra.known_zeros >> s)
                                    | high_zeros
                                    | known_zeros_from_hi(bits, hi))
                                    & m,
                                known_ones: (ra.known_ones >> s) & m,
                            }
                        } else {
                            URange::interval(bits, 0, ra.hi)
                        }
                    }
                    Bin::UDiv if rb.lo >= 1 => URange::interval(bits, ra.lo / rb.hi, ra.hi / rb.lo),
                    Bin::URem if rb.lo >= 1 => {
                        URange::interval(bits, 0, ra.hi.min(rb.hi.saturating_sub(1)))
                    }
                    _ => full,
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                let rx = get(*x);
                URange::interval(bits, rx.lo, rx.hi)
            }
            Op::Cast(Cast::Trunc, x) => {
                let rx = get(*x);
                if rx.hi <= m {
                    URange::interval(bits, rx.lo, rx.hi)
                } else {
                    full
                }
            }
            Op::Select(c, t, f) => {
                let mut rt = get(*t);
                let mut rf = get(*f);
                // Recognize inline bounds-clamp select: `select (x < K), x, fallback`.
                let c = resolve(repl, *c);
                let (t_r, f_r) = (resolve(repl, *t), resolve(repl, *f));
                if let V::Inst(ci) = c
                    && let Op::Cmp(p, ca, cb) = self.insts[ci as usize].op
                    && (pred::IUGT..=pred::IULE).contains(&p)
                    && let Some((_, k)) = self.int_k(cb)
                {
                    if ca == t_r {
                        if p == pred::IULT && k > 0 {
                            rt.hi = rt.hi.min(k - 1);
                            rt.lo = rt.lo.min(rt.hi);
                        } else if p == pred::IULE {
                            rt.hi = rt.hi.min(k);
                            rt.lo = rt.lo.min(rt.hi);
                        }
                    }
                    if ca == f_r {
                        if p == pred::IUGE && k > 0 {
                            rf.hi = rf.hi.min(k - 1);
                            rf.lo = rf.lo.min(rf.hi);
                        } else if p == pred::IUGT {
                            rf.hi = rf.hi.min(k);
                            rf.lo = rf.lo.min(rf.hi);
                        }
                    }
                }
                rt.union(rf)
            }
            Op::Call(f, args) => {
                let name = self.dx_name(*f);
                let opcode = self.call_opcode(args);
                if name == "flattenedThreadIdInGroup.i32" && opcode == Some(DXOP_FLATTENED_TID) {
                    if let Some(t) = threads {
                        let total = u64::from(t[0]) * u64::from(t[1]) * u64::from(t[2]);
                        if total >= 1 {
                            return URange::interval(bits, 0, (total - 1).min(m));
                        }
                    }
                } else if name == "threadIdInGroup.i32"
                    && opcode == Some(DXOP_THREAD_ID_IN_GROUP)
                    && let Some(t) = threads
                    && let Some((_, comp)) = args.get(1).and_then(|&v| self.int_k(v))
                    && (comp as usize) < 3
                {
                    let dim = u64::from(t[comp as usize]);
                    if dim >= 1 {
                        return URange::interval(bits, 0, (dim - 1).min(m));
                    }
                } else if name == "waveGetLaneIndex" && opcode == Some(DXOP_WAVE_LANE_INDEX) {
                    return URange::interval(bits, 0, max_wave.saturating_sub(1).min(m));
                } else if name == "binary.i32" && args.len() == 3 {
                    let ra = get(args[1]);
                    let rb = get(args[2]);
                    if opcode == Some(DXOP_UMIN) {
                        return URange::interval(bits, ra.lo.min(rb.lo), ra.hi.min(rb.hi));
                    }
                    if opcode == Some(DXOP_UMAX) {
                        return URange::interval(bits, ra.lo.max(rb.lo), ra.hi.max(rb.hi));
                    }
                } else if name == "unaryBits.i32"
                    && args.len() == 2
                    && opcode == Some(DXOP_COUNTBITS)
                {
                    return URange::interval(bits, 0, 32);
                }
                full
            }
            _ => full,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct URange {
    bits: u32,
    lo: u64,
    hi: u64,
    known_zeros: u64,
    known_ones: u64,
}

impl URange {
    fn full(bits: u32) -> Self {
        let m = mask(bits);
        Self {
            bits,
            lo: 0,
            hi: m,
            known_zeros: 0,
            known_ones: 0,
        }
    }

    fn constant(bits: u32, k: u64) -> Self {
        let m = mask(bits);
        let k = k & m;
        Self {
            bits,
            lo: k,
            hi: k,
            known_zeros: m & !k,
            known_ones: k,
        }
    }

    fn interval(bits: u32, lo: u64, hi: u64) -> Self {
        let m = mask(bits);
        let lo = lo.min(m);
        let hi = hi.min(m).max(lo);
        Self {
            bits,
            lo,
            hi,
            known_zeros: known_zeros_from_hi(bits, hi),
            known_ones: if lo == hi { lo } else { 0 },
        }
    }

    fn union(self, other: Self) -> Self {
        let lo = self.lo.min(other.lo);
        let hi = self.hi.max(other.hi);
        Self {
            bits: self.bits,
            lo,
            hi,
            known_zeros: (self.known_zeros & other.known_zeros)
                | known_zeros_from_hi(self.bits, hi),
            known_ones: self.known_ones & other.known_ones,
        }
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let lo = self.lo.max(other.lo);
        let hi = self.hi.min(other.hi);
        if lo > hi {
            return None;
        }
        Some(Self {
            bits: self.bits,
            lo,
            hi,
            known_zeros: (self.known_zeros
                | other.known_zeros
                | known_zeros_from_hi(self.bits, hi))
                & mask(self.bits),
            known_ones: (self.known_ones | other.known_ones) & mask(self.bits),
        })
    }
}

fn known_zeros_from_hi(bits: u32, hi: u64) -> u64 {
    let m = mask(bits);
    if hi == 0 {
        return m;
    }
    let lead = hi.leading_zeros();
    let keep = if lead == 0 {
        u64::MAX
    } else {
        u64::MAX >> lead
    };
    m & !keep
}

fn invert_ucmp(p: u8) -> u8 {
    match p {
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        _ => p,
    }
}

fn swap_ucmp(p: u8) -> u8 {
    match p {
        pred::IUGT => pred::IULT,
        pred::IULT => pred::IUGT,
        pred::IUGE => pred::IULE,
        pred::IULE => pred::IUGE,
        _ => p,
    }
}

fn eval_ucmp_range(p: u8, a: URange, b: URange) -> Option<bool> {
    match p {
        pred::IULT => {
            if a.hi < b.lo {
                Some(true)
            } else if a.lo >= b.hi {
                Some(false)
            } else {
                None
            }
        }
        pred::IULE => {
            if a.hi <= b.lo {
                Some(true)
            } else if a.lo > b.hi {
                Some(false)
            } else {
                None
            }
        }
        pred::IUGT => {
            if a.lo > b.hi {
                Some(true)
            } else if a.hi <= b.lo {
                Some(false)
            } else {
                None
            }
        }
        pred::IUGE => {
            if a.lo >= b.hi {
                Some(true)
            } else if a.hi < b.lo {
                Some(false)
            } else {
                None
            }
        }
        pred::EQ => {
            if a.hi < b.lo || b.hi < a.lo {
                Some(false)
            } else if a.lo == a.hi && b.lo == b.hi && a.lo == b.lo {
                Some(true)
            } else {
                None
            }
        }
        pred::NE => eval_ucmp_range(pred::EQ, a, b).map(|e| !e),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compute body with `threads` in its group, and the module's context.
    fn shell(threads: u32, wave_size: Option<u32>, host_wave: u32) -> (Module, usize) {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        m.terminate(b, Term::Ret);
        m.set_opt_context(OptContext {
            is_compute: true,
            threads: Some([threads, 1, 1]),
            wave_size,
            host_wave,
            host_min_wave: host_wave.min(32),
        });
        (m, b)
    }

    fn dx_i32(m: &mut Module, b: usize, name: &str, opcode: u32, args: &[V]) -> V {
        let i32t = m.int(32);
        let mut params = vec![i32t];
        params.extend(args.iter().map(|&a| m.type_of(a)));
        let fty = m.func_ty(i32t, params);
        let f = m.function(&format!("dx.op.{name}"), fty, Some(Attr::ReadNone), false);
        let mut all = vec![m.i32(opcode)];
        all.extend_from_slice(args);
        m.call(b, f, all)
    }

    /// `sink(v)`: keeps `v` alive.
    fn sink(m: &mut Module, b: usize, v: V) {
        let void = m.void();
        let ty = m.type_of(v);
        let fty = m.func_ty(void, vec![ty]);
        let f = m.function("sink", fty, None, false);
        m.call(b, f, vec![v]);
    }

    fn sunk(m: &Module, b: usize) -> V {
        let i = *m.blocks[b].body.last().unwrap();
        let Op::Call(_, ref args) = m.insts[i as usize].op else { panic!("no sink") };
        args[0]
    }

    fn lane_below(k: u32, wave_size: Option<u32>, host_wave: u32) -> Option<bool> {
        let (mut m, b) = shell(64, wave_size, host_wave);
        let lane = dx_i32(&mut m, b, "waveGetLaneIndex", 111, &[]);
        let kk = m.i32(k);
        let c = m.cmp(b, pred::IULT, lane, kk);
        sink(&mut m, b, c);
        m.pass_ldsrange();
        let v = sunk(&m, b);
        m.int_k(v).map(|(_, x)| x != 0)
    }

    #[test]
    fn a_lane_index_is_below_the_width_the_shader_requires_or_else_the_hosts_widest() {
        // RX 9000 / RDNA: no WaveSize, host 64: `lane < 64` holds whether the driver runs the
        // shader at 32 or at 64 lanes; `lane < 32` does not.
        assert_eq!(lane_below(64, None, 64), Some(true));
        assert_eq!(lane_below(32, None, 64), None);
        // A shader that requires 32 lanes, on any host.
        assert_eq!(lane_below(32, Some(32), 64), Some(true));
        // A host not known (a tool run): only the D3D12 maximum, 128.
        assert_eq!(lane_below(64, None, 0), None);
        assert_eq!(lane_below(128, None, 0), Some(true));
    }

    #[test]
    fn a_thread_index_clamp_to_the_group_folds_away() {
        let (mut m, b) = shell(256, None, 64);
        let tid = dx_i32(&mut m, b, "flattenedThreadIdInGroup.i32", 96, &[]);
        let last = m.i32(255);
        let clamped = dx_i32(&mut m, b, "binary.i32", 40, &[tid, last]);
        sink(&mut m, b, clamped);
        assert!(m.pass_ldsrange());
        assert_eq!(sunk(&m, b), tid);
        // A smaller clamp is a real one and stays.
        let (mut m, b) = shell(256, None, 64);
        let tid = dx_i32(&mut m, b, "flattenedThreadIdInGroup.i32", 96, &[]);
        let k = m.i32(127);
        let clamped = dx_i32(&mut m, b, "binary.i32", 40, &[tid, k]);
        sink(&mut m, b, clamped);
        assert!(!m.pass_ldsrange());
        assert_eq!(sunk(&m, b), clamped);
    }

    #[test]
    fn arithmetic_that_may_wrap_proves_nothing() {
        // `tid * 0x0100_0000 + 0x8000_0000` can wrap past 2^32: its compare stays.
        let (mut m, b) = shell(256, None, 64);
        let tid = dx_i32(&mut m, b, "flattenedThreadIdInGroup.i32", 96, &[]);
        let big = m.i32(0x0100_0000);
        let scaled = m.bin(b, Bin::Mul, tid, big);
        let off = m.i32(0x8000_0000);
        let at = m.bin(b, Bin::Add, scaled, off);
        let k = m.i32(0x8000_0000);
        let c = m.cmp(b, pred::IUGE, at, k);
        sink(&mut m, b, c);
        assert!(!m.pass_ldsrange());
    }

    #[test]
    fn a_dominating_guard_bounds_the_blocks_it_dominates_only() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, inside, join] = std::array::from_fn(|_| m.new_block());
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![]);
        let f = m.function("unknown", fty, None, false);
        let x = m.call(entry, f, vec![]);
        let sixteen = m.i32(16);
        let small = m.cmp(entry, pred::IULT, x, sixteen);
        m.terminate(entry, Term::CondBr(small, inside, join));
        let thirty_two = m.i32(32);
        let c_in = m.cmp(inside, pred::IULT, x, thirty_two);
        sink(&mut m, inside, c_in);
        m.terminate(inside, Term::Br(join));
        let c_out = m.cmp(join, pred::IULT, x, thirty_two);
        sink(&mut m, join, c_out);
        m.terminate(join, Term::Ret);
        assert!(m.pass_ldsrange());
        assert_eq!(m.int_k(sunk(&m, inside)), Some((1, 1)));
        assert_eq!(sunk(&m, join), c_out);
    }
}
