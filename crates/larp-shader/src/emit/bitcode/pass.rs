//! The pass runner: each optimisation pass runs by name through [`Pipeline::run`], which can
//! check the module after it ([`Module::verify`]), print the IR after it, count the passes
//! that changed the module (and the ones that said they did and did not), and stop after the
//! n-th pass to find which one made a shader wrong.
//!
//! Ported from KittyGasm v0.6.3 (`emit/bitcode/pass.rs`, GPL-3.0-or-later). Differences:
//! - The switches are not environment variables (AGENTS.md: no new `LARP_*`). `larp translate`
//!   sets them once, before any shader is translated ([`set_instrument`]); the runtime never does,
//!   so with none set a pass runs exactly as it did without the runner and a translation is
//!   byte for byte the same.
//! - No `PassConfig`: theirs holds a flag for each of their passes (and their tuning table);
//!   ours decide each from `LARP_SHADER_OPT` (`emit::shader_opt`), as before.
//!
//! Nothing here reads the wave width of the host.

use std::fmt::Write as _;
use std::hash::Hasher as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;

use super::Module;

/// What to do around each pass. The default does nothing. (Not even in unit tests: nine of the
/// optimiser's own fixtures build calls whose arguments do not match their declarations, which
/// the checker rightly refuses; the checker is run over every real shader instead.)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Instrument {
    /// Check the module before the first pass and after each one; a fault panics, naming the pass.
    pub verify: bool,
    /// Print the IR after these passes (`*`: every one).
    pub print_after: Vec<String>,
    /// Run only the first n passes of a shader (counted over the whole run, in order).
    pub bisect: Option<usize>,
    /// Append one JSON line a shader to this file: each pass, its runs, and how often it changed the module.
    pub stats: Option<PathBuf>,
}

static SET: OnceLock<Instrument> = OnceLock::new();

/// Sets the instrument for the process. Only the first call counts: the switches are fixed
/// before the first shader is translated. Returns whether this call was the one.
pub(crate) fn set_instrument(instrument: Instrument) -> bool {
    SET.set(instrument).is_ok()
}

impl Instrument {
    pub(crate) fn current() -> &'static Self {
        static NONE: OnceLock<Instrument> = OnceLock::new();
        SET.get().unwrap_or_else(|| NONE.get_or_init(Instrument::default))
    }

    fn prints_after(&self, name: &str) -> bool {
        self.print_after.iter().any(|p| p == "*" || p == name)
    }

    fn counts(&self) -> bool {
        self.stats.is_some()
    }

    fn none(&self) -> bool {
        !self.verify && self.print_after.is_empty() && self.bisect.is_none() && self.stats.is_none()
    }
}

/// What a pass returns, as far as the runner reads it: whether it says it changed the module.
pub(crate) trait Outcome: Default {
    fn reported(&self) -> Option<bool>;
}

impl Outcome for bool {
    fn reported(&self) -> Option<bool> {
        Some(*self)
    }
}

impl Outcome for () {
    fn reported(&self) -> Option<bool> {
        None
    }
}

impl Outcome for usize {
    fn reported(&self) -> Option<bool> {
        Some(*self != 0)
    }
}

/// A pass that returns what it found, not whether it changed anything (the blocks dead-code
/// elimination reached).
impl Outcome for Vec<bool> {
    fn reported(&self) -> Option<bool> {
        None
    }
}

impl<T> Outcome for Option<T> {
    fn reported(&self) -> Option<bool> {
        Some(self.is_some())
    }
}

impl<T: Default> Outcome for (bool, T) {
    fn reported(&self) -> Option<bool> {
        Some(self.0)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Counter {
    pub name: &'static str,
    pub runs: u32,
    pub skipped: u32,
    pub reported: u32,
    pub changed: u32,
}

pub(crate) struct Pipeline<'a> {
    instrument: &'a Instrument,
    shader: u64,
    index: usize,
    counters: Vec<Counter>,
}

impl<'a> Pipeline<'a> {
    pub(crate) fn start(instrument: &'a Instrument, m: &Module) -> Self {
        let pipeline = Self { instrument, shader: crate::emit::by_hash::current_hash(), index: 0, counters: Vec::new() };
        pipeline.check(m, "input");
        pipeline.check_uniformity(m, "input");
        pipeline
    }

    /// Runs one pass. With nothing asked for this is the call and no more.
    pub(crate) fn run<R: Outcome>(&mut self, m: &mut Module, name: &'static str, pass: impl FnOnce(&mut Module) -> R) -> R {
        if self.instrument.none() {
            return pass(m);
        }
        self.index += 1;
        let at = match self.counters.iter().position(|c| c.name == name) {
            Some(at) => at,
            None => {
                self.counters.push(Counter { name, ..Counter::default() });
                self.counters.len() - 1
            }
        };
        if self.instrument.bisect.is_some_and(|limit| self.index > limit) {
            eprintln!("BISECT: NOT running pass ({}) {name} on {:016x}", self.index, self.shader);
            self.counters[at].skipped += 1;
            return R::default();
        }
        if self.instrument.bisect.is_some() {
            eprintln!("BISECT: running pass ({}) {name} on {:016x}", self.index, self.shader);
        }
        let before = self.instrument.counts().then(|| m.fingerprint());
        let outcome = pass(m);
        let counter = &mut self.counters[at];
        counter.runs += 1;
        counter.reported += u32::from(outcome.reported() == Some(true));
        if let Some(before) = before {
            counter.changed += u32::from(m.fingerprint() != before);
        }
        self.check(m, name);
        if self.instrument.prints_after(name) {
            eprintln!("*** IR for {:016x} after pass ({}) {name} ***\n{}", self.shader, self.index, m.print_ir());
        }
        outcome
    }

    fn check(&self, m: &Module, name: &str) {
        if self.instrument.verify
            && let Err(fault) = m.verify()
        {
            panic!("{:016x}: module fails verification after {name} (pass {}): {fault}", self.shader, self.index);
        }
    }

    /// With verification on: the uniformity analysis agrees with itself on the module
    /// ([`Module::check_uniformity`]).
    fn check_uniformity(&self, m: &Module, when: &str) {
        if self.instrument.verify
            && let Err(why) = m.check_uniformity()
        {
            panic!("{:016x}: uniformity analysis fails its self-check at {when}: {why}", self.shader);
        }
    }

    /// Checks the finished module, and writes the shader's line of the statistics file, when one was asked for.
    pub(crate) fn finish(self, m: &Module) {
        self.check_uniformity(m, "the end");
        let Some(path) = &self.instrument.stats else { return };
        let line = stats_line(self.shader, &self.counters);
        static FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _held = FILE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if let Err(e) = written {
            eprintln!("pass statistics {}: {e}", path.display());
        }
    }
}

pub(crate) fn stats_line(shader: u64, counters: &[Counter]) -> String {
    let mut line = format!("{{\"shader\":\"{shader:016x}\",\"passes\":[");
    for (i, c) in counters.iter().enumerate() {
        let sep = if i == 0 { "" } else { "," };
        let _ = write!(
            line,
            "{sep}{{\"name\":\"{}\",\"runs\":{},\"skipped\":{},\"reported\":{},\"changed\":{}}}",
            c.name, c.runs, c.skipped, c.reported, c.changed
        );
    }
    line.push_str("]}\n");
    line
}

struct Feed(std::hash::DefaultHasher);

impl std::fmt::Write for Feed {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

impl Module {
    /// A hash of the placed instructions and terminators: equal before and after a pass that
    /// changed nothing.
    pub(crate) fn fingerprint(&self) -> u64 {
        let mut feed = Feed(std::hash::DefaultHasher::new());
        for b in &self.blocks {
            let _ = write!(feed, "{:?}{:?}{:?}", b.phis, b.body, b.term);
            for &i in b.phis.iter().chain(&b.body) {
                let inst = &self.insts[i as usize];
                let _ = write!(feed, "{}{:?}", inst.ty.0, inst.op);
            }
        }
        feed.0.finish()
    }

    /// For a pass run outside a [`Pipeline`]: checks the module when verification is on.
    #[allow(dead_code)]
    pub(crate) fn verify_after(&self, name: &str) {
        if Instrument::current().verify
            && let Err(fault) = self.verify()
        {
            panic!("{:016x}: module fails verification after {name}: {fault}", crate::emit::by_hash::current_hash());
        }
    }

    pub(crate) fn print_ir(&self) -> String {
        let mut out = String::new();
        for (i, t) in self.types.iter().enumerate() {
            let _ = writeln!(out, "t{i} = {t:?}");
        }
        for (i, (ty, c)) in self.consts.iter().enumerate() {
            let _ = writeln!(out, "c{i} = t{} {c:?}", ty.0);
        }
        for (b, block) in self.blocks.iter().enumerate() {
            let _ = writeln!(out, "b{b}:");
            for &i in block.phis.iter().chain(&block.body) {
                let inst = &self.insts[i as usize];
                let _ = writeln!(out, "  %{i} = t{} {:?}", inst.ty.0, inst.op);
            }
            let _ = writeln!(out, "  {:?}", block.term);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Bin, Term, V};
    use super::*;

    fn counted() -> Instrument {
        Instrument { stats: Some("unused".into()), ..Instrument::default() }
    }

    fn adder() -> (Module, V) {
        let mut m = Module::default();
        let void = m.void();
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        m.function("main", fty, None, true);
        let b = m.new_block();
        let one = m.i32(1);
        let sum = m.bin(b, Bin::Add, one, one);
        m.terminate(b, Term::Ret);
        (m, sum)
    }

    #[test]
    fn with_nothing_asked_a_pass_is_only_called() {
        let instrument = Instrument::default();
        assert!(instrument.none());
        let (mut m, _) = adder();
        let mut p = Pipeline::start(&instrument, &m);
        // Not even counted: no pass, no counter, no check.
        p.run(&mut m, "breaks", |m| m.blocks[0].term = None);
        assert!(p.counters.is_empty());
        assert_eq!(p.index, 0);
    }

    #[test]
    fn counts_reported_against_actual_changes() {
        let instrument = counted();
        let (mut m, sum) = adder();
        let mut p = Pipeline::start(&instrument, &m);
        assert!(p.run(&mut m, "claims", |_| true));
        p.run(&mut m, "edits", |m| {
            let V::Inst(i) = sum else { unreachable!() };
            m.blocks[0].body.retain(|&x| x != i);
            false
        });
        p.run(&mut m, "claims", |_| false);
        p.run(&mut m, "silent", |_| ());
        assert_eq!(
            p.counters,
            [
                Counter { name: "claims", runs: 2, skipped: 0, reported: 1, changed: 0 },
                Counter { name: "edits", runs: 1, skipped: 0, reported: 0, changed: 1 },
                Counter { name: "silent", runs: 1, skipped: 0, reported: 0, changed: 0 },
            ]
        );
    }

    #[test]
    fn bisect_runs_only_the_first_passes() {
        let instrument = Instrument { bisect: Some(2), ..counted() };
        let (mut m, _) = adder();
        let mut p = Pipeline::start(&instrument, &m);
        let mut ran = Vec::new();
        for name in ["a", "b", "c", "d"] {
            let reported = p.run(&mut m, name, |_| {
                ran.push(name);
                true
            });
            assert_eq!(reported, ran.last() == Some(&name));
        }
        assert_eq!(ran, ["a", "b"]);
        assert_eq!(p.counters.iter().map(|c| (c.runs, c.skipped)).collect::<Vec<_>>(), [(1, 0), (1, 0), (0, 1), (0, 1)]);
    }

    #[test]
    #[should_panic(expected = "after breaks (pass 1)")]
    fn verification_names_the_pass_that_broke_the_module() {
        let instrument = Instrument { verify: true, ..Instrument::default() };
        let (mut m, _) = adder();
        let mut p = Pipeline::start(&instrument, &m);
        p.run(&mut m, "breaks", |m| m.blocks[0].term = None);
    }

    #[test]
    fn an_option_reports_whether_it_holds_something() {
        assert_eq!(Some(3).reported(), Some(true));
        assert_eq!(None::<u8>.reported(), Some(false));
    }

    #[test]
    fn stats_are_one_json_line() {
        let line = stats_line(0xab, &[Counter { name: "licm", runs: 3, skipped: 1, reported: 2, changed: 1 }]);
        assert_eq!(
            line,
            "{\"shader\":\"00000000000000ab\",\"passes\":[{\"name\":\"licm\",\"runs\":3,\"skipped\":1,\"reported\":2,\"changed\":1}]}\n"
        );
    }

    #[test]
    fn prints_every_placed_instruction() {
        let (m, sum) = adder();
        let V::Inst(i) = sum else { unreachable!() };
        let text = m.print_ir();
        assert!(text.contains(&format!("  %{i} = t")), "{text}");
        assert!(text.contains("b0:\n"), "{text}");
        assert!(text.contains("Some(Ret)"), "{text}");
    }
}
