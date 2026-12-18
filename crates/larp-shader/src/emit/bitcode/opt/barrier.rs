//! [`super::BARRIER`]: compute shaders' `dx.op.barrier` calls trimmed where no data can pass
//! through them (KittyGasm v0.6.3 `d2.rs`, D2-1). Exact on every GPU.
//!
//! - A fence for LDS (`TGSM`) goes where no LDS write can have happened on any path to it: LDS
//!   starts undefined, so a read before such a barrier reads nothing a later write could spoil.
//!   UAV fences go only in a shader that reads and writes no UAV at all.
//! - The sync itself goes in a shader that writes no LDS, no UAV and no output (its threads
//!   cannot see each other), outside divergent control flow.
//! - Barriers next to each other, with only pure arithmetic between, become one.
//! - A barrier goes where an earlier one already did all it does on every path to it, with no
//!   access to the memory it fences in between (loop back edges and divergent blocks keep theirs).
//!
//! Left out of KittyGasm's pass: dropping the sync of a group that fits in one wave. That needs the
//! wave's lanes to run in lockstep, which AMD RDNA and Intel do and NVIDIA (since Volta) does not
//! promise even in convergent code: one warp's lanes must sync to share LDS. A barrier that
//! keeps its sync here always keeps it as the shader wrote it; no shader's wave width changes.
//!
//! An access counts as LDS by its pointer's address space (3), as the IR states it, not by
//! tracing the pointer to a global (KittyGasm counts an untraced LDS pointer as UAV memory, which could
//! hide an LDS write and drop a needed LDS fence); a pointer of unknown space, and a writing call
//! the pass does not know, count as both.

use super::super::uniform_analysis::{Scope, UniformAnalysis};
use super::*;

// DXIL barrier mode bits (`dx.op.barrier`, opcode 80).
const BARRIER_SYNC: u32 = 1;
const BARRIER_UAV_GLOBAL: u32 = 2;
const BARRIER_UAV_GROUP: u32 = 4;
const BARRIER_TGSM: u32 = 8;

/// DXIL's address space for group-shared memory (LDS).
const LDS_SPACE: u32 = 3;

/// What a shader's reached instructions do to memory, by class.
#[derive(Default, Clone, Copy)]
struct MemSummary {
    has_lds_write: bool,
    has_uav_read: bool,
    has_uav_write: bool,
    has_rovs: bool,
    has_other_writes: bool,
}

/// What one instruction does to memory, by class.
#[derive(Default, Clone, Copy)]
struct InstMemEffect {
    lds_read: bool,
    lds_write: bool,
    uav_read: bool,
    uav_write: bool,
    atomic: bool,
    rov: bool,
    /// Outputs, discard, stream and mesh output writes, and any writing call not known here.
    other_write: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PtrClass {
    Lds,
    Other,
    Unknown,
}

impl Module {
    fn ptr_class(&self, p: V) -> PtrClass {
        match self.types.get(self.type_of(p).0 as usize) {
            Some(TypeDef::Ptr(_, LDS_SPACE)) => PtrClass::Lds,
            Some(TypeDef::Ptr(..)) => PtrClass::Other,
            _ => PtrClass::Unknown,
        }
    }

    fn is_rov_handle(&self, h: V) -> bool {
        self.handle_annotation(h).is_some_and(|(kind, _)| kind & 0x2000 != 0)
    }

    fn set_barrier_mode(&mut self, i: u32, mode: u32) {
        let k = self.i32(mode);
        if let Op::Call(_, args) = &mut self.insts[i as usize].op
            && args.len() == 2
        {
            args[1] = k;
        }
    }

    fn mem_summary(&self, reached: &[bool], effects: &[Effect]) -> MemSummary {
        let mut s = MemSummary::default();
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                let e = self.inst_mem_effect(i, effects);
                s.has_lds_write |= e.lds_write;
                s.has_uav_read |= e.uav_read;
                s.has_uav_write |= e.uav_write || e.atomic;
                s.has_rovs |= e.rov;
                s.has_other_writes |= e.other_write;
            }
        }
        s
    }

    fn inst_mem_effect(&self, i: u32, effects: &[Effect]) -> InstMemEffect {
        let mut e = InstMemEffect::default();
        let read = |e: &mut InstMemEffect, p: V| match self.ptr_class(p) {
            PtrClass::Lds => e.lds_read = true,
            PtrClass::Other if self.is_const_global_ptr(p) => {}
            PtrClass::Other => e.uav_read = true,
            PtrClass::Unknown => {
                e.lds_read = true;
                e.uav_read = true;
            }
        };
        let write = |e: &mut InstMemEffect, p: V| match self.ptr_class(p) {
            PtrClass::Lds => e.lds_write = true,
            PtrClass::Other => e.uav_write = true,
            PtrClass::Unknown => {
                e.lds_write = true;
                e.uav_write = true;
            }
        };
        match &self.insts[i as usize].op {
            Op::Load(p) => read(&mut e, *p),
            Op::Store(p, _) => write(&mut e, *p),
            Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => {
                e.atomic = true;
                read(&mut e, *p);
                write(&mut e, *p);
            }
            Op::Call(f, args) => {
                let name = self.dx_name(*f);
                if name == "barrier" {
                    return e;
                }
                if name.starts_with("atomic") {
                    e.atomic = true;
                    e.uav_read = true;
                    e.uav_write = true;
                    e.rov = args.get(1).is_some_and(|&h| self.is_rov_handle(h));
                    return e;
                }
                if name.starts_with("rawBufferStore") || name.starts_with("bufferStore") || name.starts_with("textureStore")
                {
                    e.uav_write = true;
                    e.rov = args.get(1).is_some_and(|&h| self.is_rov_handle(h));
                    return e;
                }
                if name.starts_with("rawBufferLoad")
                    || name.starts_with("bufferLoad")
                    || name.starts_with("textureLoad")
                    || name.starts_with("sample")
                    || name.starts_with("textureGather")
                {
                    match args.get(1) {
                        Some(&h) if self.is_rov_handle(h) => {
                            e.rov = true;
                            e.uav_read = true;
                        }
                        Some(&h) if self.is_uav_handle(h) => e.uav_read = true,
                        Some(_) => {}
                        None => e.uav_read = true,
                    }
                    return e;
                }
                if name.starts_with("storeOutput")
                    || name.starts_with("emit")
                    || name.starts_with("cut")
                    || name == "discard"
                    || name == "setMeshOutputCounts"
                {
                    e.other_write = true;
                    return e;
                }
                if effects[*f as usize] == Effect::Writes {
                    // A writing call not known here: it may write anything.
                    e.lds_write = true;
                    e.uav_write = true;
                    e.other_write = true;
                }
            }
            _ => {}
        }
        e
    }

    /// [`super::BARRIER`].
    pub(super) fn pass_barrier(&mut self) -> bool {
        let ctx = self.opt_ctx;
        if !ctx.is_compute || self.blocks.is_empty() {
            return false;
        }
        if !self.blocks.iter().any(|blk| blk.body.iter().any(|&i| self.barrier_mode(i).is_some())) {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let reached = self.reached();
        let summary = self.mem_summary(&reached, &effects);
        let unified = UniformAnalysis::new(self, Scope::of_context(&ctx));
        let unif = self.wave_uniformity(&tree, &ctx, &unified);
        let n_blocks = self.blocks.len();
        let mut removed = vec![false; self.insts.len()];
        let mut changed = false;

        // Whether a UAV write (or atomic, or ROV access) or an LDS write can have run on some
        // path from the entry to each block; loop back edges carry them round.
        let mut uav_in = vec![false; n_blocks];
        let mut uav_out = vec![false; n_blocks];
        let mut lds_in = vec![false; n_blocks];
        let mut lds_out = vec![false; n_blocks];
        let mut settled = false;
        for _ in 0..32 {
            let mut df_changed = false;
            for &b in &tree.order {
                let new_uav_in = tree.preds[b].iter().any(|&p| uav_out[p]);
                let new_lds_in = tree.preds[b].iter().any(|&p| lds_out[p]);
                let (mut cur_uav, mut cur_lds) = (new_uav_in, new_lds_in);
                for &i in &self.blocks[b].body {
                    let e = self.inst_mem_effect(i, &effects);
                    cur_uav |= e.uav_write || e.atomic || e.rov;
                    cur_lds |= e.lds_write;
                }
                if new_uav_in != uav_in[b] || cur_uav != uav_out[b] || new_lds_in != lds_in[b] || cur_lds != lds_out[b] {
                    uav_in[b] = new_uav_in;
                    uav_out[b] = cur_uav;
                    lds_in[b] = new_lds_in;
                    lds_out[b] = cur_lds;
                    df_changed = true;
                }
            }
            if !df_changed {
                settled = true;
                break;
            }
        }
        if !settled {
            uav_in.fill(true);
            lds_in.fill(true);
        }

        // Step 1: each barrier, by what it fences.
        for &b in &tree.order {
            let (mut cur_uav, mut cur_lds) = (uav_in[b], lds_in[b]);
            for i in self.blocks[b].body.clone() {
                let Some(mut mode) = self.barrier_mode(i) else {
                    let e = self.inst_mem_effect(i, &effects);
                    cur_uav |= e.uav_write || e.atomic || e.rov;
                    cur_lds |= e.lds_write;
                    continue;
                };
                let orig = mode;
                if !summary.has_lds_write || !cur_lds {
                    mode &= !BARRIER_TGSM;
                }
                if (!summary.has_uav_write || !cur_uav) && !summary.has_uav_read && !summary.has_rovs {
                    mode &= !(BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP);
                }
                // No thread writes anything another could read: nothing to wait for.
                if !summary.has_lds_write
                    && !summary.has_uav_write
                    && !summary.has_rovs
                    && !summary.has_other_writes
                    && !unif.block_div_group[b]
                {
                    mode &= !BARRIER_SYNC;
                }
                // DXIL has no sync without a fence: a sync that stays keeps its fences.
                if mode == BARRIER_SYNC {
                    mode = orig;
                }
                if mode == 0 {
                    removed[i as usize] = true;
                    changed = true;
                } else if mode != orig {
                    self.set_barrier_mode(i, mode);
                    changed = true;
                }
            }
        }

        // Step 2: barriers next to each other (only pure instructions between) become one.
        for &b in &tree.order {
            let mut prev: Option<(u32, u32)> = None;
            for i in self.blocks[b].body.clone() {
                if removed[i as usize] {
                    continue;
                }
                if let Some(mode) = self.barrier_mode(i) {
                    if let Some((prev_i, prev_mode)) = prev {
                        let combined = prev_mode | mode;
                        if combined != prev_mode {
                            self.set_barrier_mode(prev_i, combined);
                        }
                        removed[i as usize] = true;
                        prev = Some((prev_i, combined));
                        changed = true;
                    } else {
                        prev = Some((i, mode));
                    }
                    continue;
                }
                let pure = match &self.insts[i as usize].op {
                    Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) | Op::Gep(..) => true,
                    Op::Load(p) => self.is_const_global_ptr(*p),
                    Op::Call(f, _) => effects[*f as usize] == Effect::Pure,
                    _ => false,
                };
                if !pure {
                    prev = None;
                }
            }
        }

        // Step 3: what every path to a point has had fenced since its last access of that memory;
        // a barrier that adds nothing to it goes. Divergent blocks keep their barriers.
        let all_bits = BARRIER_SYNC | BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP | BARRIER_TGSM;
        let mut avail_in = vec![0u32; n_blocks];
        let mut avail_out = vec![all_bits; n_blocks];
        avail_out[0] = 0;
        let step = |avail: u32, i: u32, removed: &[bool]| -> u32 {
            if removed[i as usize] {
                return avail;
            }
            if let Some(mode) = self.barrier_mode(i) {
                return avail | mode;
            }
            let e = self.inst_mem_effect(i, &effects);
            if e.atomic || e.rov || e.other_write {
                return 0;
            }
            let mut next = avail;
            if e.lds_read || e.lds_write {
                next &= !(BARRIER_SYNC | BARRIER_TGSM);
            }
            if e.uav_read || e.uav_write {
                next &= !(BARRIER_SYNC | BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP);
            }
            next
        };
        let mut settled = false;
        for _ in 0..16 {
            let mut df_changed = false;
            for &b in &tree.order {
                let new_in = if b == 0 || tree.preds[b].is_empty() {
                    0
                } else {
                    tree.preds[b].iter().fold(all_bits, |acc, &p| acc & avail_out[p])
                };
                let mut cur = new_in;
                for &i in &self.blocks[b].body {
                    cur = step(cur, i, &removed);
                }
                if new_in != avail_in[b] || cur != avail_out[b] {
                    avail_in[b] = new_in;
                    avail_out[b] = cur;
                    df_changed = true;
                }
            }
            if !df_changed {
                settled = true;
                break;
            }
        }
        if !settled {
            avail_in.fill(0);
        }
        for &b in &tree.order {
            if unif.block_div_group[b] {
                continue;
            }
            let mut cur = avail_in[b];
            for i in self.blocks[b].body.clone() {
                if removed[i as usize] {
                    continue;
                }
                if let Some(mode) = self.barrier_mode(i) {
                    if mode & !cur == 0 {
                        removed[i as usize] = true;
                        changed = true;
                        continue;
                    }
                    cur |= mode;
                } else {
                    cur = step(cur, i, &removed);
                }
            }
        }

        if changed {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| !removed[i as usize]);
            }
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
        lds: V,
        uav: V,
        barrier: V,
    }

    /// A compute body of `threads` (one dimension), with one LDS word and one device word.
    fn shell(threads: u32, compute: bool) -> T {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        m.set_opt_context(OptContext {
            is_compute: compute,
            threads: Some([threads, 1, 1]),
            wave_size: None,
            host_wave: 64,
            host_min_wave: 32,
        });
        let i32t = m.int(32);
        let lds = m.global("lds", i32t, LDS_SPACE);
        let uav = m.global("uav", i32t, 1);
        let bty = m.func_ty(void, vec![i32t, i32t]);
        let barrier = m.function("dx.op.barrier", bty, Some(Attr::NoDuplicate), false);
        T { m, b, lds, uav, barrier }
    }

    impl T {
        fn barrier(&mut self, mode: u32) {
            let op = self.m.i32(80);
            let mode = self.m.i32(mode);
            self.m.call(self.b, self.barrier, vec![op, mode]);
        }
        fn store(&mut self, p: V) {
            let k = self.m.i32(7);
            self.m.store(self.b, p, k);
        }
        fn load(&mut self, p: V) {
            let x = self.m.load(self.b, p);
            let void = self.m.void();
            let i32t = self.m.int(32);
            let fty = self.m.func_ty(void, vec![i32t]);
            let f = self.m.function("sink", fty, Some(Attr::ReadNone), false);
            self.m.call(self.b, f, vec![x]);
        }
        fn run(&mut self) -> Vec<u32> {
            self.m.terminate(self.b, Term::Ret);
            self.m.pass_barrier();
            self.m.blocks[self.b].body.iter().filter_map(|&i| self.m.barrier_mode(i)).collect()
        }
    }

    const GROUP_SYNC: u32 = BARRIER_SYNC | BARRIER_TGSM;

    #[test]
    fn a_barrier_lds_data_passes_through_is_kept() {
        let mut t = shell(256, true);
        let lds = t.lds;
        t.store(lds);
        t.barrier(GROUP_SYNC);
        t.load(lds);
        assert_eq!(t.run(), vec![GROUP_SYNC]);
    }

    #[test]
    fn a_group_that_fits_one_wave_keeps_its_sync() {
        // KittyGasm dropped this sync (32 threads in one wave); NVIDIA does not promise one warp's lanes
        // run together, so it stays, on every card.
        let mut t = shell(32, true);
        let lds = t.lds;
        t.store(lds);
        t.barrier(GROUP_SYNC);
        t.load(lds);
        assert_eq!(t.run(), vec![GROUP_SYNC]);
    }

    #[test]
    fn an_lds_write_through_a_pointer_the_pass_cannot_trace_keeps_the_fence() {
        let mut t = shell(256, true);
        let i32t = t.m.int(32);
        let pty = t.m.ptr_in(i32t, LDS_SPACE);
        let fty = t.m.func_ty(pty, vec![]);
        let f = t.m.function("lds_slot", fty, None, false);
        let p = t.m.call(t.b, f, vec![]);
        t.store(p);
        t.barrier(GROUP_SYNC);
        let lds = t.lds;
        t.load(lds);
        assert_eq!(t.run(), vec![GROUP_SYNC]);
    }

    #[test]
    fn a_shader_whose_threads_share_nothing_needs_no_barrier() {
        let mut t = shell(256, true);
        let uav = t.uav;
        t.barrier(GROUP_SYNC);
        t.load(uav);
        assert!(t.run().is_empty());
    }

    #[test]
    fn adjacent_barriers_become_one_and_a_covered_one_goes() {
        let mut t = shell(256, true);
        let lds = t.lds;
        t.store(lds);
        t.barrier(BARRIER_SYNC | BARRIER_TGSM);
        t.barrier(BARRIER_SYNC | BARRIER_TGSM);
        t.load(lds);
        assert_eq!(t.run(), vec![GROUP_SYNC]);
    }

    #[test]
    fn an_lds_access_between_two_barriers_keeps_both() {
        let mut t = shell(256, true);
        let lds = t.lds;
        t.store(lds);
        t.barrier(GROUP_SYNC);
        t.load(lds);
        t.store(lds);
        t.barrier(GROUP_SYNC);
        t.load(lds);
        assert_eq!(t.run(), vec![GROUP_SYNC, GROUP_SYNC]);
    }

    #[test]
    fn only_compute_shaders_are_touched() {
        let mut t = shell(256, false);
        let uav = t.uav;
        t.barrier(GROUP_SYNC);
        t.load(uav);
        assert_eq!(t.run(), vec![GROUP_SYNC]);
    }
}
