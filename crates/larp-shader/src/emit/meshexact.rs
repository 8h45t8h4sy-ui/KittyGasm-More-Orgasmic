//! `LARP_MESH_EXACT`: mesh programs tell the host their own vertex and
//! primitive counts instead of the declared maxima.
//!
//! The console program sends its counts from thread 0 in one allocation
//! request (`s_sendmsg` 9, `m0 = vertices | primitives << 12`), inside a
//! branch only thread 0 takes; DXIL wants one `setMeshOutputCounts` that
//! dominates every output write, with the same values in every thread. The
//! two count values are made in the block before that branch, which every
//! lane runs ([`plan`]): the call goes at that block's exit.
//!
//! Modes adapted from larp-more-better 0.7.0 hotfix 1. Live (`1`, or unset) is the default;
//! `0` keeps the declared maxima.
//! - `report`: the maxima stay live; thread 0 of each group adds its counts
//!   to the host's report buffer (`shader::mesh_report_slot`), the host
//!   prints them (`larp-gpu`'s `meshreport`); programs are tallied by class
//!   at translation ([`summary`]).
//! - `verify`: `report` plus must-be-zero counters (`cut_*`, `over_max`,
//!   `unequal`), still with the maxima live, and at translation the exact
//!   form is lowered as well and compared with the live one
//!   (`shape_mismatch`).
//! - `1` (default): live exact counts, no report buffer. A program without a
//!   plan keeps the maxima, counted by reason.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::container::SigElement;
use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, M0, Program, Reg, Value};

/// The mode of [`mesh_exact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshExact {
    Off,
    Report,
    Verify,
    Live,
}

impl MeshExact {
    /// The switch's value for this mode.
    pub fn name(self) -> &'static str {
        match self {
            MeshExact::Off => "0",
            MeshExact::Report => "report",
            MeshExact::Verify => "verify",
            MeshExact::Live => "1",
        }
    }

    /// Whether translations add to the report buffer.
    pub fn counts(self) -> bool {
        matches!(self, MeshExact::Report | MeshExact::Verify)
    }
}

/// Unset, empty and unknown values give live exact counts (the default since the
/// counter audit: 8,765 of 8,765 programs exact, 0 shape mismatches, 0 cut writes);
/// `0` and `off` keep the declared maxima.
fn parse(v: Option<&str>) -> MeshExact {
    match v.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "report" => MeshExact::Report,
        "verify" => MeshExact::Verify,
        "0" | "off" => MeshExact::Off,
        _ => MeshExact::Live,
    }
}

pub(super) fn configured() -> MeshExact {
    static SET: std::sync::OnceLock<MeshExact> = std::sync::OnceLock::new();
    if super::shader_opt() & super::MESH_EXACT == 0 {
        return MeshExact::Off;
    }
    *SET.get_or_init(|| parse(std::env::var("LARP_MESH_EXACT").ok().as_deref()))
}

thread_local! {
    /// The mode a lowering on this thread runs in, over the switch ([`with_mode`]).
    static FORCE: Cell<Option<MeshExact>> = const { Cell::new(None) };
}

/// The mode translations run in: `LARP_MESH_EXACT` (part of the shader
/// cache's key, `crate::SWITCHES`), or the one [`with_mode`] sets.
pub fn mesh_exact() -> MeshExact {
    FORCE.get().unwrap_or_else(|| configured())
}

/// Whether a lowering on this thread runs under [`with_mode`].
pub(super) fn forced() -> bool {
    FORCE.get().is_some()
}

/// Runs `f` with lowerings on this thread in mode `m` (verify's second,
/// exact lowering).
pub(super) fn with_mode<R>(m: MeshExact, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<MeshExact>);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE.set(self.0);
        }
    }
    let _guard = Reset(FORCE.replace(Some(m)));
    f()
}

/// Where the counts are and where the call goes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Plan {
    /// IR block D: the request block's immediate dominator; the call goes at its exit.
    pub block: usize,
    pub vertices: Value,
    pub primitives: Value,
}

const SHAPE: &str = "m0 shape";

/// The count plan of mesh program `p` whose exports lie in `export_blocks`,
/// or why there is none.
pub(super) fn plan(
    p: &Program,
    export_blocks: &HashSet<usize>,
    alloc_req: u16,
) -> Result<Plan, &'static str> {
    let requests: Vec<(usize, usize)> = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(b, blk)| {
            blk.insts
                .iter()
                .enumerate()
                .map(move |(i, inst)| (b, i, inst))
        })
        .filter(|(_, _, inst)| {
            inst.name() == "s_sendmsg"
                && matches!(inst.fields, Fields::Sopp { imm } if imm & 0xF == alloc_req)
        })
        .map(|(b, i, _)| (b, i))
        .collect();
    let &[(a, ri)] = &requests[..] else {
        return Err("requests");
    };
    let mut def: HashMap<Value, (usize, usize)> = HashMap::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        for (i, inst) in blk.insts.iter().enumerate() {
            for &(_, w) in &inst.writes {
                def.insert(w, (b, i));
            }
        }
    }
    let inst_at = |(b, i): (usize, usize)| &p.blocks[b].insts[i];
    let scalar_src = |inst: &crate::ir::Inst, k: usize| -> Option<Value> {
        let Fields::Sop { src, .. } = &inst.fields else {
            return None;
        };
        match src.get(k)? {
            &Operand::Scalar { code, dwords: 1 } => inst.read(Reg::S(code)),
            _ => None,
        }
    };
    // a value through its plain copies
    let moves = |mut v: Value| -> Value {
        for _ in 0..64 {
            match def.get(&v).map(|&s| inst_at(s)) {
                Some(inst) if inst.name() == "s_mov_b32" => match scalar_src(inst, 0) {
                    Some(w) => v = w,
                    None => break,
                },
                _ => break,
            }
        }
        v
    };
    let m0 = inst_at((a, ri)).read(Reg::S(M0)).ok_or(SHAPE)?;
    let or = def.get(&moves(m0)).map(|&s| inst_at(s)).ok_or(SHAPE)?;
    if or.name() != "s_or_b32" {
        return Err(SHAPE);
    }
    let sides = [
        scalar_src(or, 0).ok_or(SHAPE)?,
        scalar_src(or, 1).ok_or(SHAPE)?,
    ]
    .map(|w| moves(w));
    let shifted = |v: Value| -> Option<Value> {
        let inst = def.get(&v).map(|&s| inst_at(s))?;
        let Fields::Sop { src, .. } = &inst.fields else {
            return None;
        };
        let by_12 = matches!(
            src.get(1),
            Some(Operand::Const(140)) | Some(Operand::Literal(12))
        );
        (inst.name() == "s_lshl_b32" && by_12)
            .then(|| scalar_src(inst, 0))
            .flatten()
            .map(|w| moves(w))
    };
    let (vertices, primitives) = match (shifted(sides[0]), shifted(sides[1])) {
        (None, Some(pr)) => (sides[0], pr),
        (Some(pr), None) => (sides[1], pr),
        _ => return Err(SHAPE),
    };
    // V and P: made outside the request block (not by its instructions, not by its joins)
    let phis_a: HashSet<Value> = p.blocks[a].phis.iter().map(|phi| phi.value).collect();
    for v in [vertices, primitives] {
        if def.get(&v).is_some_and(|d| d.0 == a) || phis_a.contains(&v) {
            return Err(SHAPE);
        }
    }
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; p.blocks.len()];
    for (n, &b) in order.iter().enumerate() {
        index[b] = n;
    }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let d = idom[a];
    if d == usize::MAX || d == a {
        return Err("request in the entry");
    }
    // every block reached from the entry without passing D
    let without_d = reached(p, 0, d);
    if export_blocks.contains(&d) || export_blocks.iter().any(|&e| without_d[e]) {
        return Err("export not behind");
    }
    let ends = |b: usize| matches!(p.blocks[b].exit, Exit::End | Exit::Indirect);
    if d != 0 && (0..p.blocks.len()).any(|b| without_d[b] && ends(b)) {
        return Err("not every lane");
    }
    // D again from its own successors: a loop
    let mut again = vec![false; p.blocks.len()];
    let mut stack: Vec<usize> = p.blocks[d].exit.successors().to_vec();
    while let Some(b) = stack.pop() {
        if b == d {
            return Err("in a loop");
        }
        if !std::mem::replace(&mut again[b], true) {
            stack.extend(p.blocks[b].exit.successors());
        }
    }
    Ok(Plan {
        block: d,
        vertices,
        primitives,
    })
}

/// The blocks reached from `from` without entering `avoid` (`from` itself
/// counts unless it is `avoid`).
fn reached(p: &Program, from: usize, avoid: usize) -> Vec<bool> {
    let mut seen = vec![false; p.blocks.len()];
    if from == avoid {
        return seen;
    }
    let mut stack = vec![from];
    seen[from] = true;
    while let Some(b) = stack.pop() {
        for s in p.blocks[b].exit.successors() {
            if s != avoid && !seen[s] {
                seen[s] = true;
                stack.push(s);
            }
        }
    }
    seen
}

/// Whether host block `dom` dominates every block of `blocks` in the graph
/// `succ` from `entry`.
pub(super) fn dominates_all(
    succ: &[Vec<usize>],
    entry: usize,
    dom: usize,
    blocks: &[usize],
) -> bool {
    if dom >= succ.len() || entry >= succ.len() || blocks.iter().any(|&b| b >= succ.len()) {
        return false;
    }
    if dom == entry {
        return true;
    }
    let mut seen = vec![false; succ.len()];
    let mut stack = vec![entry];
    seen[entry] = true;
    while let Some(b) = stack.pop() {
        for &s in &succ[b] {
            if s != dom && !seen[s] {
                seen[s] = true;
                stack.push(s);
            }
        }
    }
    blocks
        .iter()
        .all(|&b| b < succ.len() && (b == dom || !seen[b]))
}

/// What verify compares between the live (maxima) lowering and the exact
/// one of a program: the outputs' signatures and declared maxima, the
/// count calls and output writes, the wave size; and, of the exact one,
/// whether its count call dominates every output write in the host's own
/// block graph.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Shape {
    pub count_calls: u32,
    pub vertex_stores: u32,
    pub primitive_stores: u32,
    pub index_writes: u32,
    pub outputs: Vec<SigElement>,
    pub prims: Vec<SigElement>,
    pub max: (u32, u32),
    pub wave: Option<u32>,
    /// Exact form: the call dominates every write (`true` for the maxima form, whose call is
    /// in the entry block).
    pub dominated: bool,
}

/// Mesh programs lowered, by class: `exact` or the reason the plan failed.
static CLASSES: Mutex<BTreeMap<&'static str, u64>> = Mutex::new(BTreeMap::new());
/// Verify: programs whose two forms were compared, and those that differed.
static SHAPES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// Verify: the first programs that differed (hashes), for the summary.
static MISMATCHED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Counts one lowered mesh program in `class`.
pub(super) fn tally(class: &'static str) {
    *CLASSES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(class)
        .or_insert(0) += 1;
}

/// Counts one comparison of verify's two forms.
pub(super) fn tally_shape(same: bool, hash: u64) {
    SHAPES[0].fetch_add(1, Relaxed);
    if !same {
        SHAPES[1].fetch_add(1, Relaxed);
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() < 8 {
            m.push(hash);
        }
    }
}

/// The translation-time tally as one line (`None` with the switch off):
/// mesh programs lowered this run (a translation served from the shader
/// cache is not lowered and not counted) by class, and in verify the
/// comparisons of the two forms.
pub fn summary() -> Option<String> {
    let mode = configured();
    if mode == MeshExact::Off {
        return None;
    }
    let classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let total: u64 = classes.values().sum();
    let exact = classes.get("exact").copied().unwrap_or(0);
    let pct = if total == 0 {
        0.0
    } else {
        100.0 * exact as f64 / total as f64
    };
    let fallback: Vec<String> = classes
        .iter()
        .filter(|(k, _)| **k != "exact")
        .map(|(k, n)| format!("{k}={n}"))
        .collect();
    let mut line = format!(
        "mesh exact (LARP_MESH_EXACT={}): mesh programs lowered this run {total}: exact {exact} ({pct:.1} %), \
         fallback {} [{}]",
        mode.name(),
        total - exact,
        fallback.join(", ")
    );
    if mode == MeshExact::Verify {
        let mismatched = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let list: Vec<String> = mismatched.iter().map(|h| format!("{h:016x}")).collect();
        line.push_str(&format!(
            "; forms compared {}, shape_mismatch {} (must be 0){}",
            SHAPES[0].load(Relaxed),
            SHAPES[1].load(Relaxed),
            if list.is_empty() {
                String::new()
            } else {
                format!(" e.g. {}", list.join(" "))
            }
        ));
    }
    if mode.counts() {
        line.push_str(" (GPU output counts require mesh dispatches)");
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::{MeshExact, parse};

    #[test]
    fn live_counts_are_the_default_and_only_off_keeps_the_maxima() {
        for v in [Some("0"), Some(" Off ")] {
            assert_eq!(parse(v), MeshExact::Off);
        }
        for v in [None, Some(""), Some("1"), Some("on"), Some("yes")] {
            assert_eq!(parse(v), MeshExact::Live);
        }
        assert_eq!(parse(Some(" Report ")), MeshExact::Report);
        assert_eq!(parse(Some("verify")), MeshExact::Verify);
    }

    #[test]
    fn counts_are_taken_before_the_single_lane_request_or_left_at_maxima() {
        let build = |shift: u32| {
            // s0 = 3, s1 = 1, s2 = s1 << shift, m0 = s0 | s2.
            // A conditional branch skips the single allocation request.
            let words = [
                0xbe80_0383,
                0xbe81_0381,
                0x8f02_8001 | (shift << 8),
                0x887c_0200,
                0xbf84_0001,
                0xbf90_0009,
                0xbf81_0000,
            ];
            let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
            crate::ir::build(&code, false, 8).unwrap()
        };
        let p = build(12);
        let exports = [2].into_iter().collect();
        let plan = super::plan(&p, &exports, 9).expect("allocation in the conditional block");
        assert_eq!(plan.block, 0);
        assert_eq!(
            Some(plan.vertices),
            p.blocks[0].insts[0].write(crate::ir::Reg::S(0))
        );
        assert_eq!(
            Some(plan.primitives),
            p.blocks[0].insts[1].write(crate::ir::Reg::S(1))
        );
        assert!(super::plan(&build(11), &exports, 9).is_err());
        assert!(super::plan(&p, &[0].into_iter().collect(), 9).is_err());
        assert!(super::plan(&p, &exports, 8).is_err());
    }

    #[test]
    fn a_bypass_path_invalidates_the_count_call() {
        let graph = [vec![1, 2], vec![2], vec![3], vec![]];
        assert!(!super::dominates_all(&graph, 0, 1, &[3]));
        assert!(super::dominates_all(&graph, 0, 2, &[2, 3]));
        assert!(!super::dominates_all(&graph, 0, 0, &[4]));
    }
}

#[cfg(test)]
mod tls_tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn with_mode_restores_on_unwind() {
        assert!(!forced());
        let r = catch_unwind(AssertUnwindSafe(|| {
            with_mode(MeshExact::Live, || {
                assert!(forced());
                assert_eq!(mesh_exact(), MeshExact::Live);
                panic!("meshexact unwind");
            })
        }));
        assert!(r.is_err());
        assert!(!forced());
    }
}
