//! [`super::WAVESPLIT`]: wave intrinsics of values the same in every active lane of a wave folded
//! to those values (KittyGasm v0.6.3 `d2.rs`, D2-3, step 1). Exact.
//!
//! - `WaveReadLaneFirst(x)`, `WaveReadLaneAt(x, i)`, `WaveActiveAnyTrue(x)`, `WaveActiveBitAnd`
//!   and `BitOr`, and `WaveActiveMin` and `Max` of a wave-uniform `x` are `x`.
//! - `WaveActiveBallot(false)` is 0 in every dword. `WaveActiveBallot(p)` of a wave-uniform `p`
//!   is `p ? every lane : 0` where every lane of the wave is known active: a compute group of
//!   whole waves of a width the driver must use (the shader requires `WaveSize(64)` on a host
//!   that runs 64, giving dwords `0xffffffff, 0xffffffff, 0, 0`; or 32 lanes, by `WaveSize(32)`,
//!   or on a host whose waves are all 32 wide), with no divergence on any path before the block.
//!   Otherwise `p ? ballot(true) : 0`, from a `ballot(true)` earlier in the same block, with no
//!   `discard` between (it turns lanes into helpers, which wave operations leave out).
//!
//! A value counts as wave-uniform only where both analyses agree: this pass's own (KittyGasm's, with
//! its divergent regions and loops) and `uniform_analysis`. A wave is a whole group only where the
//! group fits the narrowest wave the shader may run in (`uniform_analysis::single_wave_group`;
//! the host's `WaveLaneCountMin`, not KittyGasm's 32, so Intel Arc's 16-lane waves are allowed for).
//!
//! Not ported: KittyGasm's step 2, which removes the LDS exchange between the two host waves of a
//! console wave on 32-lane hosts (and its two barriers). It matches KittyGasm's lowering, not ours,
//! and never runs on a 64-lane host.

use std::collections::{HashMap, HashSet};

use super::super::uniform_analysis::{Level, Scope, UniformAnalysis, single_wave_group};
use super::*;

const DXOP_CBUFFER_LOAD_LEGACY: u64 = 59;
const DXOP_GET_DIMENSIONS: u64 = 72;
const DXOP_GROUP_ID: u64 = 94;
const DXOP_WAVE_ANY_TRUE: u64 = 113;
const DXOP_WAVE_ACTIVE_BALLOT: u64 = 116;
const DXOP_WAVE_READ_LANE_AT: u64 = 117;
const DXOP_WAVE_READ_LANE_FIRST: u64 = 118;
const DXOP_WAVE_ACTIVE_OP: u64 = 119;
const DXOP_WAVE_ACTIVE_BIT: u64 = 120;
const DXOP_RAW_BUFFER_LOAD: u64 = 139;
const DXOP_ANNOTATE_HANDLE: u64 = 216;
const DXOP_CREATE_HANDLE_BINDING: u64 = 217;
const DXOP_CREATE_HANDLE_HEAP: u64 = 218;

/// Per value: the same across the group, across the active lanes of a wave. Per block: reached
/// with lanes of a wave apart since some branch before it (`ever_div_wave`).
pub(super) struct Uniformity {
    pub(super) val_wave: Vec<bool>,
    /// Reached with the group's threads apart (a non-uniform branch before, not yet rejoined).
    pub(super) block_div_group: Vec<bool>,
    pub(super) block_ever_div_wave: Vec<bool>,
}

struct NaturalLoop {
    latches: Vec<usize>,
    body: HashSet<usize>,
}

impl Module {
    /// Immediate post-dominators over the reached blocks, with a virtual exit at
    /// `self.blocks.len()`; a block that reaches no `Ret` gets the virtual exit.
    fn post_dominators(&self, reached: &[bool]) -> Vec<usize> {
        let n = self.blocks.len();
        let vexit = n;
        let mut rsuccs: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        let mut rpreds: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            match blk.term {
                Some(Term::Ret) | None => {
                    rsuccs[vexit].push(b);
                    rpreds[b].push(vexit);
                }
                Some(Term::Br(t)) => {
                    rsuccs[t].push(b);
                    rpreds[b].push(t);
                }
                Some(Term::CondBr(_, t, f)) => {
                    rsuccs[t].push(b);
                    rpreds[b].push(t);
                    if f != t {
                        rsuccs[f].push(b);
                        rpreds[b].push(f);
                    }
                }
            }
        }
        let mut seen = vec![false; n + 1];
        let mut post = Vec::new();
        let mut stack = vec![(vexit, 0usize)];
        seen[vexit] = true;
        while let Some(top) = stack.last_mut() {
            let (u, k) = *top;
            top.1 += 1;
            match rsuccs[u].get(k) {
                Some(&v) if !seen[v] => {
                    seen[v] = true;
                    stack.push((v, 0));
                }
                Some(_) => {}
                None => {
                    post.push(u);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let mut rpo = vec![usize::MAX; n + 1];
        for (i, &u) in post.iter().enumerate() {
            rpo[u] = i;
        }
        let mut ipdom = vec![usize::MAX; n + 1];
        ipdom[vexit] = vexit;
        let mut changed = true;
        while changed {
            changed = false;
            for &u in &post[1..] {
                let mut new = usize::MAX;
                for &p in &rpreds[u] {
                    if ipdom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while rpo[x] > rpo[y] {
                            x = ipdom[x];
                        }
                        while rpo[y] > rpo[x] {
                            y = ipdom[y];
                        }
                    }
                    new = x;
                }
                if ipdom[u] != new {
                    ipdom[u] = new;
                    changed = true;
                }
            }
        }
        for slot in ipdom.iter_mut().take(n) {
            if *slot == usize::MAX {
                *slot = vexit;
            }
        }
        ipdom
    }

    /// Natural loops, from back edges `latch -> header` where `header` dominates `latch`.
    fn wave_natural_loops(&self, tree: &Tree) -> Vec<NaturalLoop> {
        let mut by_header: HashMap<usize, Vec<usize>> = HashMap::new();
        for &b in &tree.order {
            for &s in successors(self.blocks[b].term).iter() {
                if tree.dominates(s, b) {
                    by_header.entry(s).or_default().push(b);
                }
            }
        }
        let rank: HashMap<usize, usize> = tree.order.iter().enumerate().map(|(i, &b)| (b, i)).collect();
        let mut headers: Vec<usize> = by_header.keys().copied().collect();
        headers.sort_by_key(|h| rank[h]);
        headers
            .into_iter()
            .map(|header| {
                let latches = by_header.remove(&header).unwrap_or_default();
                let mut body = HashSet::new();
                body.insert(header);
                let mut work: Vec<usize> = latches.iter().copied().filter(|&l| body.insert(l)).collect();
                while let Some(u) = work.pop() {
                    for &p in &tree.preds[u] {
                        if body.insert(p) {
                            work.push(p);
                        }
                    }
                }
                NaturalLoop { latches, body }
            })
            .collect()
    }

    /// KittyGasm's uniformity of values and blocks, each value further held to what `unified` proves.
    pub(super) fn wave_uniformity(&self, tree: &Tree, ctx: &OptContext, unified: &UniformAnalysis) -> Uniformity {
        let n_blocks = self.blocks.len();
        let n_insts = self.insts.len();
        let reached = self.reached();
        let ipdom = self.post_dominators(&reached);
        let loops = self.wave_natural_loops(tree);
        let single_wave = single_wave_group(ctx);

        let proven = |i: u32, level: Level| !unified.reached(V::Inst(i)) || unified.level(V::Inst(i)) <= level;
        let mut val_group = vec![false; n_insts];
        let mut val_wave = vec![false; n_insts];
        let mut block_div_group = vec![false; n_blocks];
        let mut block_div_wave = vec![false; n_blocks];
        let mut block_ever_div_wave = vec![false; n_blocks];

        let is_g = |val_group: &[bool], v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(i) => val_group[i as usize],
        };
        let is_w = |val_wave: &[bool], v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(i) => val_wave[i as usize],
        };

        // To a fixed point: values from the blocks' divergence, then the blocks from the values'
        // branches. Once divergent, a block stays so.
        let mut settled = false;
        for _ in 0..8 {
            let mut next_g = vec![false; n_insts];
            let mut next_w = vec![false; n_insts];
            for _ in 0..4 {
                let mut val_changed = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        let Op::Phi(inc) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let g = !inc.is_empty()
                            && !block_div_group[b]
                            && inc.iter().all(|&(v, from)| !block_div_group[from] && is_g(&next_g, v));
                        let w = g
                            || (!inc.is_empty()
                                && !block_div_wave[b]
                                && inc.iter().all(|&(v, from)| !block_div_wave[from] && is_w(&next_w, v)));
                        let g = (g || (single_wave && w)) && proven(p, Level::Group);
                        let w = w && proven(p, Level::Wave);
                        val_changed |= next_g[p as usize] != g || next_w[p as usize] != w;
                        next_g[p as usize] = g;
                        next_w[p as usize] = w;
                    }
                    for &i in &self.blocks[b].body {
                        let (g, w) = self.inst_wave_uniformity(i, &next_g, &next_w, single_wave);
                        let (g, w) = (g && proven(i, Level::Group), w && proven(i, Level::Wave));
                        val_changed |= next_g[i as usize] != g || next_w[i as usize] != w;
                        next_g[i as usize] = g;
                        next_w[i as usize] = w;
                    }
                }
                if !val_changed {
                    break;
                }
            }

            let mut next_div_g = vec![false; n_blocks];
            let mut next_div_w = vec![false; n_blocks];
            let mut next_ever_g = vec![false; n_blocks];
            let mut next_ever_w = vec![false; n_blocks];
            // From a divergent branch at `d`: its region up to `d`'s post-dominator, and every block
            // reachable after it (`ever`).
            let mark_region = |div: &mut [bool], ever: &mut [bool], d: usize, stop: usize| {
                let mut stack: Vec<usize> = successors(self.blocks[d].term).to_vec();
                let mut seen_r = vec![false; n_blocks];
                while let Some(u) = stack.pop() {
                    if u == stop || seen_r[u] {
                        continue;
                    }
                    seen_r[u] = true;
                    div[u] = true;
                    stack.extend(successors(self.blocks[u].term).iter().copied().filter(|&s| !seen_r[s]));
                }
                let mut stack: Vec<usize> = successors(self.blocks[d].term).to_vec();
                while let Some(u) = stack.pop() {
                    if ever[u] {
                        continue;
                    }
                    ever[u] = true;
                    stack.extend(successors(self.blocks[u].term).iter().copied().filter(|&s| !ever[s]));
                }
            };
            for &d in &tree.order {
                let Some(Term::CondBr(c, t, f)) = self.blocks[d].term else {
                    continue;
                };
                if t == f {
                    continue;
                }
                if !is_g(&next_g, c) {
                    mark_region(&mut next_div_g, &mut next_ever_g, d, ipdom[d]);
                }
                if !is_w(&next_w, c) {
                    mark_region(&mut next_div_w, &mut next_ever_w, d, ipdom[d]);
                }
            }
            // A loop with any non-uniform exit or latch: its whole body is divergent.
            for lp in &loops {
                let (mut div_g, mut div_w) = (false, false);
                for &b in &lp.body {
                    let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                        continue;
                    };
                    if !lp.body.contains(&t) || !lp.body.contains(&f) || lp.latches.contains(&b) {
                        div_g |= !is_g(&next_g, c) || next_div_g[b];
                        div_w |= !is_w(&next_w, c) || next_div_w[b];
                    }
                }
                for &b in &lp.body {
                    if div_g {
                        next_div_g[b] = true;
                        next_ever_g[b] = true;
                    }
                    if div_w {
                        next_div_w[b] = true;
                        next_ever_w[b] = true;
                    }
                }
            }

            let same = next_div_g == block_div_group
                && next_div_w == block_div_wave
                && next_g == val_group
                && next_w == val_wave;
            val_group = next_g;
            val_wave = next_w;
            block_div_group = next_div_g;
            block_div_wave = next_div_w;
            block_ever_div_wave = next_ever_w;
            if same {
                settled = true;
                break;
            }
        }
        if !settled {
            val_wave.fill(false);
            block_div_group.fill(true);
            block_ever_div_wave.fill(true);
        }
        Uniformity { val_wave, block_div_group, block_ever_div_wave }
    }

    /// One instruction's `(group-uniform, wave-uniform)`, from its operands'.
    fn inst_wave_uniformity(&self, i: u32, g: &[bool], w: &[bool], single_wave: bool) -> (bool, bool) {
        let is_g = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(k) => g[k as usize],
        };
        let is_w = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(k) => w[k as usize],
        };
        let all_g = |op: &Op| {
            let mut ok = true;
            for_each_operand(op, |v| ok &= is_g(v));
            ok
        };
        let all_w = |op: &Op| {
            let mut ok = true;
            for_each_operand(op, |v| ok &= is_w(v));
            ok
        };
        let op = &self.insts[i as usize].op;
        let (ug, uw) = match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) | Op::Gep(..) => {
                (all_g(op), all_w(op))
            }
            Op::Load(p) if self.is_const_global_ptr(*p) => (is_g(*p), is_w(*p)),
            Op::Call(f, args) => {
                let name = self.dx_name(*f);
                let opcode = self.call_opcode(args);
                if (name.starts_with("groupId") && opcode == Some(DXOP_GROUP_ID)) || name == "waveGetLaneCount" {
                    (true, true)
                } else if (name.starts_with("cbufferLoadLegacy")
                    && args.len() == 3
                    && opcode == Some(DXOP_CBUFFER_LOAD_LEGACY))
                    || (name == "getDimensions" && opcode == Some(DXOP_GET_DIMENSIONS))
                    || (name == "createHandleFromBinding" && opcode == Some(DXOP_CREATE_HANDLE_BINDING))
                    || (name == "createHandleFromHeap" && opcode == Some(DXOP_CREATE_HANDLE_HEAP))
                    || (name == "annotateHandle" && opcode == Some(DXOP_ANNOTATE_HANDLE))
                    || ((name.starts_with("unary")
                        || name.starts_with("binary")
                        || name.starts_with("tertiary")
                        || name.starts_with("quaternary")
                        || name.starts_with("legacyF")
                        || name.starts_with("dot")
                        || name == "makeDouble.f64"
                        || name == "splitDouble.f64"
                        || name.starts_with("isSpecialFloat"))
                        && self.funcs.get(*f as usize).is_some_and(|func| func.attr == Some(Attr::ReadNone)))
                {
                    (all_g(op), all_w(op))
                } else if name.starts_with("rawBufferLoad")
                    && args.len() >= 3
                    && opcode == Some(DXOP_RAW_BUFFER_LOAD)
                    && !self.is_uav_handle(args[1])
                {
                    // A read-only view at a uniform place reads the same in every lane; the host's
                    // slot tables are the same for the whole group.
                    let g_ok = self.is_host_table_handle(args[1]) && is_g(args[1]) && is_g(args[2]);
                    (g_ok, is_w(args[1]) && is_w(args[2]))
                } else if (name.starts_with("waveReadLaneFirst")
                    && args.len() == 2
                    && opcode == Some(DXOP_WAVE_READ_LANE_FIRST))
                    || (name == "waveActiveBallot" && opcode == Some(DXOP_WAVE_ACTIVE_BALLOT))
                    || (name == "waveAnyTrue" && opcode == Some(DXOP_WAVE_ANY_TRUE))
                    || (name.starts_with("waveActiveOp") && opcode == Some(DXOP_WAVE_ACTIVE_OP))
                    || (name.starts_with("waveActiveBit") && opcode == Some(DXOP_WAVE_ACTIVE_BIT))
                {
                    // The same in every active lane of a wave, not across waves.
                    (false, true)
                } else if name.starts_with("waveReadLaneAt") && args.len() == 3 && opcode == Some(DXOP_WAVE_READ_LANE_AT)
                {
                    (false, is_w(args[2]))
                } else {
                    (false, false)
                }
            }
            _ => (false, false),
        };
        (ug || (single_wave && uw), uw || ug)
    }

    /// [`super::WAVESPLIT`].
    pub(super) fn pass_wavesplit(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let ctx = self.opt_ctx;
        let tree = self.dominator_tree();
        let unified = UniformAnalysis::new(self, Scope::of_context(&ctx));
        let unif = self.wave_uniformity(&tree, &ctx, &unified);
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut substituted: Vec<u32> = Vec::new();
        let mut changed = false;

        // The ballot dwords of a whole wave, where every lane of it is known to run: the shader's
        // groups are whole waves of a width the driver must use. 64 lanes: two full dwords.
        let threads_total = ctx.threads.map(|t| t[0].saturating_mul(t[1]).saturating_mul(t[2])).unwrap_or(0);
        let all_32 = ctx.host_wave == 32 && ctx.host_min_wave == 32;
        let full_wave_dwords: Option<(u32, u32)> = if ctx.is_compute && threads_total > 0 {
            if (ctx.wave_size == Some(32) || (ctx.wave_size.is_none() && all_32)) && threads_total.is_multiple_of(32) {
                Some((u32::MAX, 0))
            } else if ctx.wave_size == Some(64) && ctx.host_wave >= 64 && threads_total.is_multiple_of(64) {
                Some((u32::MAX, u32::MAX))
            } else {
                None
            }
        } else {
            None
        };

        let is_wave_unif = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(k) => unif.val_wave[k as usize],
        };

        let mut ballot_zero: HashSet<u32> = HashSet::new();
        let mut ballot_full: HashMap<u32, (V, u32, u32)> = HashMap::new();
        let mut ballot_from_live: HashMap<u32, (V, V)> = HashMap::new();

        for &b in &tree.order {
            let mut live_true_ballot: Option<V> = None;
            for i in self.blocks[b].body.clone() {
                match self.insts[i as usize].op.clone() {
                    Op::Call(f, args) => {
                        let name = self.dx_name(f);
                        let opcode = self.call_opcode(&args);
                        if name == "discard" {
                            // Discarded lanes turn helpers: no ballot before stands for one after.
                            live_true_ballot = None;
                        } else if (name.starts_with("waveReadLaneFirst")
                            && args.len() == 2
                            && opcode == Some(DXOP_WAVE_READ_LANE_FIRST))
                            || (name.starts_with("waveReadLaneAt")
                                && args.len() == 3
                                && opcode == Some(DXOP_WAVE_READ_LANE_AT))
                            || (name == "waveAnyTrue" && args.len() == 2 && opcode == Some(DXOP_WAVE_ANY_TRUE))
                            || (name.starts_with("waveActiveBit")
                                && args.len() == 3
                                && opcode == Some(DXOP_WAVE_ACTIVE_BIT)
                                && matches!(self.int_k(args[2]), Some((_, 0 | 1))))
                            || (name.starts_with("waveActiveOp")
                                && args.len() == 4
                                && opcode == Some(DXOP_WAVE_ACTIVE_OP)
                                && matches!(self.int_k(args[2]), Some((_, 2 | 3))))
                        {
                            let x = resolve(&repl, args[1]);
                            if is_wave_unif(x) {
                                repl[i as usize] = Some(x);
                                substituted.push(i);
                                changed = true;
                            }
                        } else if name == "waveActiveBallot" && args.len() == 2 && opcode == Some(DXOP_WAVE_ACTIVE_BALLOT) {
                            let p = resolve(&repl, args[1]);
                            if self.int_k(p).is_some_and(|(_, k)| k == 0) {
                                ballot_zero.insert(i);
                            } else if is_wave_unif(p) && unified.resolves_at(&repl, args[1], b, Level::Wave) {
                                if !unif.block_ever_div_wave[b]
                                    && let Some((d0, d1)) = full_wave_dwords
                                {
                                    ballot_full.insert(i, (p, d0, d1));
                                } else if self.int_k(p).is_some_and(|(_, k)| k != 0) {
                                    live_true_ballot = Some(V::Inst(i));
                                } else if let Some(live) = live_true_ballot {
                                    ballot_from_live.insert(i, (p, live));
                                }
                            }
                        }
                    }
                    Op::Extract(agg, dword) => {
                        let V::Inst(bi) = resolve(&repl, agg) else { continue };
                        if ballot_zero.contains(&bi) {
                            repl[i as usize] = Some(self.i32(0));
                            changed = true;
                        } else if let Some(&(p, d0, d1)) = ballot_full.get(&bi) {
                            let word = match dword {
                                0 => d0,
                                1 => d1,
                                _ => 0,
                            };
                            if word == 0 {
                                repl[i as usize] = Some(self.i32(0));
                            } else if self.int_k(p).is_some_and(|(_, k)| k != 0) {
                                repl[i as usize] = Some(self.i32(word));
                            } else {
                                let k = self.i32(word);
                                let z = self.i32(0);
                                self.insts[i as usize].op = Op::Select(p, k, z);
                            }
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
        }

        // `Extract(ballot(p), k)` from a live ballot: `p ? Extract(live, k) : 0`, the new extract
        // placed right before the old one.
        if !ballot_from_live.is_empty() {
            for &b in &tree.order {
                let old_body = std::mem::take(&mut self.blocks[b].body);
                let mut new_body = Vec::with_capacity(old_body.len());
                for i in old_body {
                    if let Op::Extract(agg, dword) = self.insts[i as usize].op
                        && let V::Inst(bi) = resolve(&repl, agg)
                        && let Some(&(p, live)) = ballot_from_live.get(&bi)
                    {
                        let ty = self.insts[i as usize].ty;
                        let ext = self.insts.len() as u32;
                        self.insts.push(Inst { ty, op: Op::Extract(live, dword) });
                        repl.push(None);
                        let z = self.i32(0);
                        self.insts[i as usize].op = Op::Select(p, V::Inst(ext), z);
                        new_body.push(ext);
                        changed = true;
                    }
                    new_body.push(i);
                }
                self.blocks[b].body = new_body;
            }
        }

        if changed {
            unified.keep_uniform_substitutions(&mut repl, &substituted);
            self.apply_range_rewrites(&repl);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct T {
        m: Module,
        b: usize,
        i32t: Ty,
        ballot_ty: Ty,
    }

    fn shell(pixel: bool, threads: u32, wave_size: Option<u32>, host_wave: u32, host_min_wave: u32) -> T {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        m.set_pixel(pixel);
        m.set_opt_context(OptContext {
            is_compute: !pixel,
            threads: (!pixel).then_some([threads, 1, 1]),
            wave_size,
            host_wave,
            host_min_wave,
        });
        let i32t = m.int(32);
        let ballot_ty = m.named_struct("dx.types.fouri32", vec![i32t, i32t, i32t, i32t]);
        T { m, b, i32t, ballot_ty }
    }

    impl T {
        fn dx(&mut self, name: &str, ret: Ty, opcode: u32, args: &[V]) -> V {
            let i32t = self.i32t;
            let mut params = vec![i32t];
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            let f = self.m.function(&format!("dx.op.{name}"), fty, Some(Attr::ReadNone), false);
            let mut all = vec![self.m.i32(opcode)];
            all.extend_from_slice(args);
            self.m.call(self.b, f, all)
        }
        /// A value the same in the whole group: the group's id compared with 3.
        fn uniform_bool(&mut self) -> V {
            let i32t = self.i32t;
            let zero = self.m.i32(0);
            let g = self.dx("groupId.i32", i32t, 94, &[zero]);
            let three = self.m.i32(3);
            self.m.cmp(self.b, pred::EQ, g, three)
        }
        fn lane_bool(&mut self) -> V {
            let i32t = self.i32t;
            let zero = self.m.i32(0);
            let t = self.dx("threadId.i32", i32t, 93, &[zero]);
            let three = self.m.i32(3);
            self.m.cmp(self.b, pred::EQ, t, three)
        }
        fn ballot(&mut self, p: V) -> V {
            let ty = self.ballot_ty;
            self.dx("waveActiveBallot", ty, 116, &[p])
        }
        fn sink(&mut self, v: V) {
            let void = self.m.void();
            let ty = self.m.type_of(v);
            let fty = self.m.func_ty(void, vec![ty]);
            let f = self.m.function("sink", fty, None, false);
            self.m.call(self.b, f, vec![v]);
        }
        fn finish(&mut self) -> bool {
            self.m.terminate(self.b, Term::Ret);
            self.m.pass_wavesplit()
        }
        /// What each `sink` got, in order.
        fn sunk(&self) -> Vec<V> {
            self.m.blocks[self.b]
                .body
                .iter()
                .filter_map(|&i| match &self.m.insts[i as usize].op {
                    Op::Call(f, args) if self.m.funcs[*f as usize].name == "sink" => Some(args[0]),
                    _ => None,
                })
                .collect()
        }
        /// `p ? k : 0` with `p` the given value, or the constant `k`.
        fn word(&self, v: V) -> Option<(Option<V>, u64)> {
            if let Some((_, k)) = self.m.int_k(v) {
                return Some((None, k));
            }
            let V::Inst(i) = v else { return None };
            match self.m.insts[i as usize].op {
                Op::Select(p, k, z) if self.m.int_k(z) == Some((32, 0)) => Some((Some(p), self.m.int_k(k)?.1)),
                _ => None,
            }
        }
    }

    #[test]
    fn a_first_lane_read_of_a_wave_uniform_value_is_that_value() {
        let mut t = shell(false, 64, None, 64, 32);
        let i32t = t.i32t;
        let zero = t.m.i32(0);
        let g = t.dx("groupId.i32", i32t, 94, &[zero]);
        let first = t.dx("waveReadLaneFirst.i32", i32t, 118, &[g]);
        t.sink(first);
        let tid = t.dx("threadId.i32", i32t, 93, &[zero]);
        let lane_first = t.dx("waveReadLaneFirst.i32", i32t, 118, &[tid]);
        t.sink(lane_first);
        assert!(t.finish());
        assert_eq!(t.sunk(), vec![g, lane_first]);
    }

    /// The four ballot dwords of `ballot(p)` after the pass, `p` wave-uniform.
    fn ballot_words(threads: u32, wave_size: Option<u32>, host_wave: u32, host_min_wave: u32) -> Vec<Option<(Option<V>, u64)>> {
        let mut t = shell(false, threads, wave_size, host_wave, host_min_wave);
        let p = t.uniform_bool();
        let ballot = t.ballot(p);
        for k in 0..4 {
            let w = t.m.extract(t.b, ballot, k);
            t.sink(w);
        }
        t.finish();
        let sunk = t.sunk();
        let words: Vec<_> = sunk.iter().map(|&v| t.word(v)).collect();
        for w in words.iter().flatten() {
            assert!(w.0.is_none_or(|q| q == p), "the select is on the ballot's own predicate");
        }
        words
    }

    #[test]
    fn a_whole_wave64_ballot_is_two_full_dwords_and_two_zero_ones() {
        // RX 9000: the shader requires wave 64, its groups are whole 64-lane waves.
        let w = ballot_words(128, Some(64), 64, 32);
        assert_eq!(w.iter().map(|w| w.map(|x| x.1)).collect::<Vec<_>>(), vec![
            Some(0xffff_ffff),
            Some(0xffff_ffff),
            Some(0),
            Some(0)
        ]);
    }

    #[test]
    fn with_no_required_width_an_amd_ballot_is_not_taken_as_whole() {
        // The driver may run it at 32 or at 64 lanes: no constant mask.
        let w = ballot_words(128, None, 64, 32);
        assert!(w.iter().all(Option::is_none), "{w:?}");
    }

    #[test]
    fn an_intel_arc_ballot_is_not_taken_as_32_lanes() {
        // Arc: widest 32, narrowest 16; a shader with no required width may run at 16.
        assert!(ballot_words(64, None, 32, 16).iter().all(Option::is_none));
        // NVIDIA: every wave 32 lanes.
        let w = ballot_words(64, None, 32, 32);
        assert_eq!(w.iter().map(|w| w.map(|x| x.1)).collect::<Vec<_>>(), vec![
            Some(0xffff_ffff),
            Some(0),
            Some(0),
            Some(0)
        ]);
    }

    #[test]
    fn a_ballot_after_a_lane_dependent_branch_is_not_taken_as_whole() {
        let mut t = shell(false, 64, Some(64), 64, 32);
        let c = t.lane_bool();
        let [inside, join] = std::array::from_fn(|_| t.m.new_block());
        t.m.terminate(t.b, Term::CondBr(c, inside, join));
        t.m.terminate(inside, Term::Br(join));
        t.b = join;
        let p = t.uniform_bool();
        let ballot = t.ballot(p);
        let w = t.m.extract(t.b, ballot, 0);
        t.sink(w);
        t.finish();
        assert!(t.word(t.sunk()[0]).is_none());
    }

    #[test]
    fn a_discard_ends_what_an_earlier_ballot_says_of_the_live_lanes() {
        for discard in [false, true] {
            let mut t = shell(true, 0, None, 64, 32);
            let yes = t.m.bool(true);
            let live = t.ballot(yes);
            let w0 = t.m.extract(t.b, live, 0);
            t.sink(w0);
            if discard {
                let void = t.m.void();
                let lane = t.lane_bool();
                t.dx("discard", void, 82, &[lane]);
            }
            let p = t.uniform_bool();
            let later = t.ballot(p);
            let w1 = t.m.extract(t.b, later, 0);
            t.sink(w1);
            t.finish();
            let rewritten = matches!(t.sunk()[1], V::Inst(i) if matches!(t.m.insts[i as usize].op, Op::Select(..)));
            assert_eq!(rewritten, !discard, "discard: {discard}");
        }
    }
}
