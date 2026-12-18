//! A structural checker for the DXIL bitcode module (`Module::verify`): operand and block
//! ranges, one placement per instruction, phis that match their predecessors, operands that
//! dominate their uses, result types that follow from the operands, and the side tables that
//! name instructions. It reads the module and changes nothing, so it cannot change a
//! translation; it is run after each pass of a `pass::Pipeline` when verification is asked
//! for (always in unit tests) and says which pass left the module malformed.
//!
//! Ported from KittyGasm v0.6.3 (`emit/bitcode/verify.rs`, GPL-3.0-or-later) and fitted to
//! our module: no half-precision or vector types, no binary-op flags, and none of the
//! legacy-multiply or loop-guard side tables yet (a pass that adds one adds its check here).
//! Nothing in it depends on the width of a wave: it looks at the IR only.

use super::{Bin, Cast, Module, Op, Term, Ty, TypeDef, V, for_each_operand, pred, successors};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fault {
    pub(crate) block: Option<usize>,
    pub(crate) inst: Option<u32>,
    pub(crate) rule: &'static str,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.rule)?;
        if let Some(b) = self.block {
            write!(f, " in block {b}")?;
        }
        if let Some(i) = self.inst {
            write!(f, " at %{i}")?;
        }
        Ok(())
    }
}

type Checked = Result<(), Fault>;

fn fault(block: Option<usize>, inst: Option<u32>, rule: &'static str) -> Fault {
    Fault { block, inst, rule }
}

impl Module {
    pub(crate) fn verify(&self) -> Checked {
        self.verify_ranges()?;
        let (rpo, preds, idom) = self.analyze();
        let place = self.verify_placement()?;
        let read = self.live();
        let reachable = {
            let mut r = vec![false; self.blocks.len()];
            rpo.iter().for_each(|&b| r[b] = true);
            r
        };
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        let available_at_end = |v: V, b: usize| match v {
            V::Inst(x) => place[x as usize].is_some_and(|(d, _)| reachable[d] && dominates(d, b)),
            _ => true,
        };
        for &b in &rpo {
            let blk = &self.blocks[b];
            for (k, &i) in blk.phis.iter().chain(&blk.body).enumerate() {
                let at = |rule| fault(Some(b), Some(i), rule);
                let inst = &self.insts[i as usize];
                let is_phi = matches!(inst.op, Op::Phi(_));
                if is_phi != (k < blk.phis.len()) {
                    return Err(at("phi placement"));
                }
                if let Op::Phi(inc) = &inst.op
                    && read[i as usize]
                {
                    if preds[b].is_empty() {
                        return Err(at("live phi in a block without predecessors"));
                    }
                    let mut from: Vec<usize> = inc.iter().map(|x| x.1).collect();
                    let mut want = preds[b].clone();
                    from.sort_unstable();
                    want.sort_unstable();
                    want.dedup();
                    if from != want {
                        return Err(at("phi incoming blocks differ from predecessors"));
                    }
                    if !inc.iter().all(|&(v, q)| available_at_end(v, q)) {
                        return Err(at("phi incoming value not available at predecessor end"));
                    }
                } else if !is_phi {
                    let mut dominated = true;
                    for_each_operand(&inst.op, |v| {
                        dominated &= match v {
                            V::Inst(x) => match place[x as usize] {
                                Some((d, pos)) if d == b => pos < k,
                                Some((d, _)) => reachable[d] && dominates(d, b),
                                None => false,
                            },
                            _ => true,
                        };
                    });
                    if !dominated {
                        return Err(at("operand does not dominate use"));
                    }
                }
                self.verify_types(inst.ty, &inst.op).map_err(at)?;
            }
            match blk.term {
                None => return Err(fault(Some(b), None, "missing terminator")),
                Some(Term::CondBr(c, ..)) => {
                    if !available_at_end(c, b) {
                        return Err(fault(Some(b), None, "branch condition does not dominate branch"));
                    }
                    if !self.ty_is_int(self.type_of(c), 1) {
                        return Err(fault(Some(b), None, "branch condition is not i1"));
                    }
                }
                _ => {}
            }
        }
        self.verify_side_tables()
    }

    fn verify_ranges(&self) -> Checked {
        let n = self.blocks.len();
        if n == 0 {
            return Err(fault(None, None, "no entry block"));
        }
        let value_in_range = |v: V| match v {
            V::Global(i) => (i as usize) < self.globals.len(),
            V::Func(i) => (i as usize) < self.funcs.len(),
            V::Const(i) => (i as usize) < self.consts.len(),
            V::Inst(i) => (i as usize) < self.insts.len(),
        };
        let ty_in_range = |t: Ty| (t.0 as usize) < self.types.len();
        for (b, blk) in self.blocks.iter().enumerate() {
            if successors(blk.term).iter().any(|&s| s >= n) {
                return Err(fault(Some(b), None, "branch target out of range"));
            }
            if let Some(Term::CondBr(c, ..)) = blk.term
                && !value_in_range(c)
            {
                return Err(fault(Some(b), None, "branch condition out of range"));
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                let at = |rule| fault(Some(b), Some(i), rule);
                let Some(inst) = self.insts.get(i as usize) else {
                    return Err(at("instruction id out of range"));
                };
                if !ty_in_range(inst.ty) {
                    return Err(at("result type out of range"));
                }
                let mut ok = true;
                for_each_operand(&inst.op, |v| ok &= value_in_range(v));
                if !ok {
                    return Err(at("operand out of range"));
                }
                match &inst.op {
                    Op::Phi(inc) if inc.iter().any(|&(_, q)| q >= n) => {
                        return Err(at("phi incoming block out of range"));
                    }
                    Op::Call(f, _) if *f as usize >= self.funcs.len() => {
                        return Err(at("callee out of range"));
                    }
                    Op::Gep(t, ..) if !ty_in_range(*t) => return Err(at("gep type out of range")),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn verify_placement(&self) -> Result<Vec<Option<(usize, usize)>>, Fault> {
        let mut place: Vec<Option<(usize, usize)>> = vec![None; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            for (k, &i) in blk.phis.iter().chain(&blk.body).enumerate() {
                if place[i as usize].replace((b, k)).is_some() {
                    return Err(fault(Some(b), Some(i), "instruction placed twice"));
                }
            }
        }
        Ok(place)
    }

    fn ty_def(&self, t: Ty) -> &TypeDef {
        &self.types[t.0 as usize]
    }

    fn ty_is_int(&self, t: Ty, bits: u32) -> bool {
        *self.ty_def(t) == TypeDef::Int(bits)
    }

    fn ty_int_bits(&self, t: Ty) -> Option<u32> {
        match self.ty_def(t) {
            TypeDef::Int(b) => Some(*b),
            _ => None,
        }
    }

    fn ty_float_bits(&self, t: Ty) -> Option<u32> {
        match self.ty_def(t) {
            TypeDef::Float => Some(32),
            TypeDef::Double => Some(64),
            _ => None,
        }
    }

    fn ty_scalar_bits(&self, t: Ty) -> Option<u32> {
        self.ty_int_bits(t).or_else(|| self.ty_float_bits(t))
    }

    fn ty_pointee(&self, t: Ty) -> Option<Ty> {
        match self.ty_def(t) {
            TypeDef::Ptr(p, _) => Some(*p),
            _ => None,
        }
    }

    fn verify_types(&self, ty: Ty, op: &Op) -> Result<(), &'static str> {
        let of = |v: V| self.type_of(v);
        let need = |ok: bool, rule: &'static str| if ok { Ok(()) } else { Err(rule) };
        match op {
            Op::Bin(bin, a, b) => {
                need(of(*a) == ty && of(*b) == ty, "binary operand types differ from result")?;
                if self.ty_float_bits(ty).is_some() {
                    // (the bitcode opcode numbers are shared: 4 is `sdiv` and `fdiv`)
                    need(
                        matches!(bin, Bin::Add | Bin::Sub | Bin::Mul | Bin::SDiv),
                        "binary opcode has no float form",
                    )
                } else {
                    need(self.ty_int_bits(ty).is_some(), "binary result is not a scalar")
                }
            }
            Op::Cast(cast, v) => self.verify_cast(*cast, of(*v), ty),
            Op::Cmp(p, a, b) => {
                need(of(*a) == of(*b), "compare operand types differ")?;
                need(self.ty_is_int(ty, 1), "compare result is not i1")?;
                if self.ty_float_bits(of(*a)).is_some() {
                    need((pred::FALSE..=pred::TRUE).contains(p), "integer predicate on floats")
                } else {
                    need(self.ty_int_bits(of(*a)).is_some(), "compare of a non-scalar")?;
                    need((pred::EQ..=pred::SLE).contains(p), "float predicate on integers")
                }
            }
            Op::Select(c, t, f) => {
                need(self.ty_is_int(of(*c), 1), "select condition is not i1")?;
                need(of(*t) == ty && of(*f) == ty, "select arm types differ from result")
            }
            Op::Extract(a, idx) => {
                let field = match self.ty_def(of(*a)) {
                    TypeDef::Struct(_, fields) => fields.get(*idx as usize).copied(),
                    TypeDef::Array(n, t) if idx < n => Some(*t),
                    _ => None,
                };
                need(field == Some(ty), "extract index or type mismatch")
            }
            Op::Call(f, args) => {
                let TypeDef::Func(ret, params) = self.ty_def(self.funcs[*f as usize].ty) else {
                    return Err("callee is not a function");
                };
                need(*ret == ty, "call result type differs from callee return")?;
                need(params.len() == args.len(), "call argument count differs from callee")?;
                need(params.iter().zip(args).all(|(&p, &a)| of(a) == p), "call argument type differs from callee")
            }
            Op::Phi(inc) => need(inc.iter().all(|&(v, _)| of(v) == ty), "phi incoming type differs from result"),
            Op::Gep(t, p, idx) => {
                need(self.ty_pointee(of(*p)) == Some(*t), "gep source pointee differs")?;
                need(self.ty_pointee(ty).is_some(), "gep result is not a pointer")?;
                need(idx.iter().all(|&i| self.ty_int_bits(of(i)).is_some()), "gep index is not an integer")?;
                let TypeDef::Ptr(_, space) = *self.ty_def(of(*p)) else {
                    return Err("gep source is not a pointer");
                };
                let indexed = self.gep_indexed(*t, idx.get(1..).unwrap_or_default())?;
                need(*self.ty_def(ty) == TypeDef::Ptr(indexed, space), "gep result differs from the indexed pointer")
            }
            Op::Load(p) => need(self.ty_pointee(of(*p)) == Some(ty), "load type differs from pointee"),
            Op::Store(p, v) => {
                need(self.ty_pointee(of(*p)) == Some(of(*v)), "store value differs from pointee")?;
                need(self.is_void(ty), "store has a result")
            }
            Op::AtomicRmw(_, p, v) => {
                need(self.ty_pointee(of(*p)) == Some(of(*v)), "atomic value differs from pointee")?;
                need(of(*v) == ty, "atomic result differs from value")
            }
            Op::CmpXchg(p, e, n) => {
                need(self.ty_pointee(of(*p)) == Some(of(*n)) && of(*e) == of(*n), "cmpxchg operand types differ")?;
                let pair_ok = matches!(self.ty_def(ty), TypeDef::Struct(None, f) if f.len() == 2 && f[0] == of(*n) && self.ty_is_int(f[1], 1));
                need(pair_ok, "cmpxchg result is not {value, i1}")
            }
        }
    }

    fn gep_indexed(&self, mut t: Ty, steps: &[V]) -> Result<Ty, &'static str> {
        for &step in steps {
            t = match self.ty_def(t) {
                TypeDef::Array(_, elem) => *elem,
                TypeDef::Struct(_, fields) => {
                    let field = self.int_k(step).and_then(|(_, k)| usize::try_from(k).ok());
                    *field.and_then(|k| fields.get(k)).ok_or("gep struct index is not a constant field")?
                }
                _ => return Err("gep indexes into a scalar"),
            };
        }
        Ok(t)
    }

    fn verify_cast(&self, cast: Cast, from: Ty, to: Ty) -> Result<(), &'static str> {
        let (fi, ti) = (self.ty_int_bits(from), self.ty_int_bits(to));
        let (ff, tf) = (self.ty_float_bits(from), self.ty_float_bits(to));
        let ok = match cast {
            Cast::Trunc => matches!((fi, ti), (Some(a), Some(b)) if a > b),
            Cast::ZExt | Cast::SExt => matches!((fi, ti), (Some(a), Some(b)) if a < b),
            Cast::FpToUi | Cast::FpToSi => ff.is_some() && ti.is_some(),
            Cast::UiToFp | Cast::SiToFp => fi.is_some() && tf.is_some(),
            Cast::Bitcast => match (self.ty_scalar_bits(from), self.ty_scalar_bits(to)) {
                (Some(a), Some(b)) => a == b,
                _ => self.ty_pointee(from).is_some() && self.ty_pointee(to).is_some(),
            },
        };
        if ok { Ok(()) } else { Err("cast between incompatible types") }
    }

    /// The side tables that name blocks or instructions: the pixel blocks the lowerer proved
    /// run their quad together, and the loop-limit compares.
    fn verify_side_tables(&self) -> Checked {
        let n = self.blocks.len();
        let mut quads: Vec<usize> = self.whole_quad.iter().copied().collect();
        quads.sort_unstable();
        if let Some(&b) = quads.iter().find(|&&b| b >= n) {
            return Err(fault(Some(b), None, "whole_quad block out of range"));
        }
        for &i in &self.loop_limit_guards {
            match self.insts.get(i as usize).map(|inst| &inst.op) {
                None => return Err(fault(None, Some(i), "loop_limit_guard out of range")),
                Some(Op::Cmp(..)) => {}
                Some(_) => return Err(fault(None, Some(i), "loop_limit_guard is not a compare")),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Bin, Cast, Module, Op, Term, V, pred};

    fn shell() -> (Module, usize, usize) {
        let mut m = Module::default();
        let void = m.void();
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        m.function("main", fty, None, true);
        let entry = m.new_block();
        let exit = m.new_block();
        (m, entry, exit)
    }

    /// entry branches to `left` or `right`, both to `join`, where a phi merges them.
    fn diamond() -> (Module, [usize; 4], V, V) {
        let (mut m, entry, join) = shell();
        let left = m.new_block();
        let right = m.new_block();
        let i32t = m.int(32);
        let one = m.i32(1);
        let zero = m.i32(0);
        let c = m.cmp(entry, pred::EQ, one, zero);
        let l = m.bin(left, Bin::Add, one, one);
        let phi = m.phi(join, i32t);
        m.set_phi(phi, vec![(l, left), (zero, right)]);
        m.bin(join, Bin::Add, phi, one);
        m.terminate(entry, Term::CondBr(c, left, right));
        m.terminate(left, Term::Br(join));
        m.terminate(right, Term::Br(join));
        m.terminate(join, Term::Ret);
        (m, [entry, left, right, join], l, phi)
    }

    fn rule(m: &Module) -> &'static str {
        m.verify().expect_err("verify accepted a malformed module").rule
    }

    fn inst(v: V) -> u32 {
        let V::Inst(i) = v else { panic!("not an instruction") };
        i
    }

    #[test]
    fn accepts_a_well_formed_diamond() {
        let (m, ..) = diamond();
        assert_eq!(m.verify(), Ok(()));
    }

    #[test]
    fn rejects_a_missing_terminator() {
        let (mut m, [_, _, _, join], ..) = diamond();
        m.blocks[join].term = None;
        assert_eq!(rule(&m), "missing terminator");
    }

    #[test]
    fn rejects_a_branch_target_out_of_range() {
        let (mut m, [_, left, ..], ..) = diamond();
        m.blocks[left].term = Some(Term::Br(99));
        assert_eq!(rule(&m), "branch target out of range");
    }

    #[test]
    fn rejects_a_use_the_definition_does_not_dominate() {
        let (mut m, [_, _, right, _], l, _) = diamond();
        let one = m.i32(1);
        m.bin(right, Bin::Add, l, one);
        assert_eq!(rule(&m), "operand does not dominate use");
    }

    #[test]
    fn rejects_a_use_before_its_definition_in_one_block() {
        let (mut m, [_, left, ..], l, _) = diamond();
        let one = m.i32(1);
        let later = m.bin(left, Bin::Add, l, one);
        let body = &mut m.blocks[left].body;
        body.swap(0, 1);
        assert_eq!(inst(later), body[0]);
        assert_eq!(rule(&m), "operand does not dominate use");
    }

    #[test]
    fn rejects_a_phi_missing_a_predecessor() {
        let (mut m, [_, left, ..], l, phi) = diamond();
        m.set_phi(phi, vec![(l, left)]);
        assert_eq!(rule(&m), "phi incoming blocks differ from predecessors");
    }

    #[test]
    fn tolerates_an_unread_phi_missing_a_predecessor() {
        let (mut m, [_, left, _, join], l, phi) = diamond();
        m.set_phi(phi, vec![(l, left)]);
        m.blocks[join].body.clear();
        assert_eq!(m.verify(), Ok(()));
    }

    #[test]
    fn rejects_a_phi_of_the_wrong_type_even_when_unread() {
        let (mut m, [_, left, right, join], _, phi) = diamond();
        let f = m.f32(0);
        m.set_phi(phi, vec![(f, left), (f, right)]);
        m.blocks[join].body.clear();
        assert_eq!(rule(&m), "phi incoming type differs from result");
    }

    #[test]
    fn rejects_an_instruction_placed_twice() {
        let (mut m, [_, left, right, _], l, _) = diamond();
        m.blocks[right].body.push(inst(l));
        assert_eq!(rule(&m), "instruction placed twice");
        assert!(m.blocks[left].body.contains(&inst(l)));
    }

    #[test]
    fn rejects_an_operand_out_of_range() {
        let (mut m, [_, left, ..], ..) = diamond();
        let one = m.i32(1);
        let bad = m.bin(left, Bin::Add, one, one);
        let at = inst(bad) as usize;
        m.insts[at].op = Op::Bin(Bin::Add, V::Inst(9999), one);
        assert_eq!(rule(&m), "operand out of range");
    }

    #[test]
    fn rejects_a_binary_op_of_mixed_types() {
        let (mut m, [_, left, ..], ..) = diamond();
        let one = m.i32(1);
        let f = m.f32(0);
        let sum = m.bin(left, Bin::Add, one, one);
        let at = inst(sum) as usize;
        m.insts[at].op = Op::Bin(Bin::Add, one, f);
        assert_eq!(rule(&m), "binary operand types differ from result");
    }

    #[test]
    fn rejects_an_integer_only_opcode_on_floats() {
        let (mut m, [_, left, ..], ..) = diamond();
        let f = m.f32(0);
        m.bin(left, Bin::Xor, f, f);
        assert_eq!(rule(&m), "binary opcode has no float form");
    }

    #[test]
    fn rejects_a_cast_between_incompatible_types() {
        let (mut m, [_, left, ..], ..) = diamond();
        let one = m.i32(1);
        let i16t = m.int(16);
        let narrow = m.cast(left, Cast::ZExt, one, i16t);
        assert_eq!(inst(narrow) as usize, m.insts.len() - 1);
        assert_eq!(rule(&m), "cast between incompatible types");
    }

    #[test]
    fn rejects_a_compare_with_a_predicate_of_the_wrong_kind() {
        let (mut m, [_, left, ..], ..) = diamond();
        let f = m.f32(0);
        m.cmp(left, pred::EQ, f, f);
        assert_eq!(rule(&m), "integer predicate on floats");
        let (mut m, [_, left, ..], ..) = diamond();
        let one = m.i32(1);
        m.cmp(left, pred::OEQ, one, one);
        assert_eq!(rule(&m), "float predicate on integers");
    }

    #[test]
    fn rejects_a_branch_on_a_value_that_is_not_i1() {
        let (mut m, [entry, left, right, _], ..) = diamond();
        let one = m.i32(1);
        m.terminate(entry, Term::CondBr(one, left, right));
        assert_eq!(rule(&m), "branch condition is not i1");
    }

    #[test]
    fn rejects_a_whole_quad_block_out_of_range() {
        let (mut m, ..) = diamond();
        m.whole_quad.insert(99);
        assert_eq!(rule(&m), "whole_quad block out of range");
    }

    #[test]
    fn rejects_a_loop_limit_guard_that_is_not_a_compare() {
        let (mut m, [entry, ..], ..) = diamond();
        let one = m.i32(1);
        let sum = m.bin(entry, Bin::Add, one, one);
        m.mark_loop_limit_guard(sum);
        assert_eq!(rule(&m), "loop_limit_guard is not a compare");
        m.loop_limit_guards = vec![9999];
        assert_eq!(rule(&m), "loop_limit_guard out of range");
    }

    #[test]
    fn says_where_the_fault_is() {
        let (mut m, [_, _, _, join], ..) = diamond();
        m.blocks[join].term = None;
        let text = m.verify().unwrap_err().to_string();
        assert_eq!(text, format!("missing terminator in block {join}"));
    }
}
