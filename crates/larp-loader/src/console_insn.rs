//! Instructions of the console's processor that the host's may lack, done in
//! software.
//!
//! The title was compiled for the console's processor (Zen 2) and uses some
//! of its instructions that other processors do not have: `clzero`, `rdpru`,
//! `monitorx` and `mwaitx`, SSE4a's `extrq` and `insertq`, and `rdpid` and
//! `clwb`, which older processors lack. On a host without one, the
//! instruction raises an illegal-instruction exception; [`emulate`], called
//! by the crate's vectored handler on the faulting thread, does its work on
//! the thread's context and steps over it. Everything else is left to the
//! caller (`ud2`, the title's own trap, among it).
//!
//! The handler runs very often: the title zeroes memory with a `clzero` loop
//! all through a frame, one exception per 64-byte line. So that loop is
//! recognised and done whole in one exception, and Windows is asked as little
//! as possible. Whether memory may be written is asked once per region and
//! remembered per thread ([`Regions`]): a `VirtualQuery` walks the pages of
//! the region it answers for and takes milliseconds in the title's large
//! heaps. Whether the page after the faulting instruction's may be read, once
//! per instruction address ([`Answers`]). Nothing on the path of every
//! exception allocates or blocks.
//!
//! The decoding, the bit-field arithmetic and the loop's arithmetic touch no
//! Windows interface; the rest is compiled for Windows only.
//!
//! `insertq` with immediates is not emulated past its first execution at a
//! site: it becomes a call to native code ([`insertq_thunk`]).

mod insertq_thunk;

use iced_x86::{Code, Decoder, DecoderError, DecoderOptions, OpKind, Register};
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache, M128A};
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOMBINE, PAGE_WRITECOPY, VirtualAlloc, VirtualProtect, VirtualQuery,
};
#[cfg(windows)]
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessorNumber};

/// The host's page size: the faulting instruction's page is readable, the
/// next one need not be.
const PAGE: u64 = 0x1000;
/// The line `clzero` zeroes.
const LINE: u64 = 64;
/// The bytes decoded at `Rip`: the zeroing loop's four instructions at their
/// longest (15 bytes each).
const WINDOW: usize = 64;
/// The most bytes one exception zeroes in a loop; the loop resumes with the
/// next exception.
const ZERO_BUDGET: u64 = 1 << 30;
/// The answers a remembered region gives before it is forgotten, so that a
/// region freed or protected meanwhile does not stay writable for long.
const REGION_USES: u32 = 4096;
/// The writable regions each thread remembers, avoiding `VirtualQuery`
/// cache thrashing.
const REGION_SLOTS: usize = 16;
/// Cached decoded instructions per thread, avoiding repeated `iced_x86` decoding at hot RIPs.
#[cfg(windows)]
const DECODED_SLOTS: usize = 16;
/// Maximum byte signature cached per decoded RIP (covers single instructions and zeroing loops).
#[cfg(windows)]
const CACHE_SIG_BYTES: usize = 32;
/// The lengths a `clwb` with a memory operand can have.
const CLWB_LEN: std::ops::RangeInclusive<u64> = 4..=15;
/// The bytes left in the faulting instruction's page from which the caller
/// tells a `clwb` (it reads no further than the page).
const CALLER_READS: u64 = 15;
/// The emulated count from which every power of two is reported.
const REPORT_FROM: u64 = 1 << 16;

/// The arithmetic flags in RFLAGS.
const CF: u32 = 1 << 0;
const PF: u32 = 1 << 2;
const AF: u32 = 1 << 4;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const OF: u32 = 1 << 11;
const ARITHMETIC: u32 = CF | PF | AF | ZF | SF | OF;

/// The instructions handled, by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// `clzero`; with an address-size prefix the address is EAX.
    Clzero {
        addr32: bool,
    },
    /// The title's zeroing loop at `Rip`: `clzero` (64-bit address), `add rax,
    /// 40h`, `cmp rax, limit`, `jb` back to the `clzero`. `limit` is a general
    /// register's number.
    ZeroLoop {
        limit: usize,
    },
    /// The title's other zeroing loop, whose `clzero` is at `Rip` (see
    /// [`Loop2`]): `counter` and `limit` are general registers' numbers.
    ZeroLoop2 {
        counter: usize,
        limit: usize,
    },
    Rdpru,
    /// `rdpid`, into the general register of this number.
    Rdpid {
        reg: usize,
    },
    Monitorx,
    Mwaitx,
    /// `clwb`. `plain`: encoded as the caller's own handling knows it (`66`,
    /// a REX prefix or none, `0F AE`).
    Clwb {
        plain: bool,
    },
    /// SSE4a `extrq` on XMM register `dst`.
    Extrq {
        dst: usize,
        field: Field,
    },
    /// SSE4a `insertq` of XMM register `src`'s low bits into `dst`.
    Insertq {
        dst: usize,
        src: usize,
        field: Field,
    },
    /// A short jump where an instruction faulted: another thread put it over
    /// a `clwb` ([`jump_over`]) after this one faulted on it, so the thread
    /// resumes at the same address. Only the jump that function writes
    /// counts: two bytes, to the end of an instruction a `clwb` can be.
    Replaced,
}

/// Where an `extrq` or `insertq` takes its field's length and index from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    /// The two immediates, length first.
    Immediate { len: u8, index: u8 },
    /// The source register: its low quadword for `extrq`, its high one for
    /// `insertq` (see [`field_of`]).
    Register(usize),
}

impl Op {
    /// The name in the log, and the bit that says it was logged once.
    fn kind(self) -> (&'static str, u32) {
        match self {
            Op::Clzero { .. } => ("clzero", 1 << 0),
            Op::ZeroLoop { .. } => ("clzero loop", 1 << 1),
            Op::ZeroLoop2 { .. } => ("clzero loop (second form)", 1 << 10),
            Op::Rdpru => ("rdpru", 1 << 2),
            Op::Rdpid { .. } => ("rdpid", 1 << 3),
            Op::Monitorx => ("monitorx", 1 << 4),
            Op::Mwaitx => ("mwaitx", 1 << 5),
            Op::Clwb { .. } => ("clwb", 1 << 6),
            Op::Extrq { .. } => ("extrq", 1 << 7),
            Op::Insertq { .. } => ("insertq", 1 << 8),
            Op::Replaced => ("replaced clwb", 1 << 9),
        }
    }
}

/// What the bytes at an address are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Decoded {
    /// None: nothing of this module's.
    op: Option<Op>,
    /// The address after the instruction, or after the loop's `jb`.
    next: u64,
    /// The bytes ended before the answer was certain: the instruction at
    /// the address, or the loop that may follow a `clzero`, runs past them.
    short: bool,
}

/// What the bytes at `ip` are, decoded in 64-bit mode.
fn classify(bytes: &[u8], ip: u64) -> Decoded {
    let mut decoder = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE);
    let ins = decoder.decode();
    let short = decoder.last_error() == DecoderError::NoMoreBytes;
    let next = ins.next_ip();
    let xmm = |i: u32| xmm_number(ins.op_register(i));
    let op = match ins.code() {
        Code::Clzeroq => match zero_loop(&mut decoder, ip) {
            Tail::Loop { limit, end } => {
                return Decoded {
                    op: Some(Op::ZeroLoop { limit }),
                    next: end,
                    short: false,
                };
            }
            Tail::Not => Some(Op::Clzero { addr32: false }),
            Tail::Short => {
                return Decoded {
                    op: Some(Op::Clzero { addr32: false }),
                    next,
                    short: true,
                };
            }
        },
        Code::Clzerod => Some(Op::Clzero { addr32: true }),
        Code::Rdpru => Some(Op::Rdpru),
        Code::Rdpid_r64 => gpr_number(ins.op0_register()).map(|reg| Op::Rdpid { reg }),
        Code::Monitorxq | Code::Monitorxd => Some(Op::Monitorx),
        Code::Mwaitx => Some(Op::Mwaitx),
        Code::Clwb_m8 if ins.op0_kind() == OpKind::Memory => Some(Op::Clwb {
            plain: matches!(
                bytes,
                [0x66, 0x0f, 0xae, ..] | [0x66, 0x40..=0x4f, 0x0f, 0xae, ..]
            ),
        }),
        Code::Extrq_xmm_imm8_imm8 => xmm(0).map(|dst| Op::Extrq {
            dst,
            field: Field::Immediate {
                len: ins.immediate8(),
                index: ins.immediate8_2nd(),
            },
        }),
        Code::Extrq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Extrq {
                dst,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm_imm8_imm8 => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Immediate {
                    len: ins.immediate8(),
                    index: ins.immediate8_2nd(),
                },
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Jmp_rel8_64
            if ins.len() == 2 && CLWB_LEN.contains(&ins.near_branch_target().wrapping_sub(ip)) =>
        {
            Some(Op::Replaced)
        }
        _ => None,
    };
    Decoded { op, next, short }
}

/// What follows a `clzero`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// The zeroing loop, with its limit register's number and the address
    /// after its `jb`.
    Loop {
        limit: usize,
        end: u64,
    },
    Not,
    /// The bytes end before the loop could be told from other code.
    Short,
}

/// Whether the instructions after the `clzero` at `at` (the decoder is past
/// it) are the rest of the zeroing loop.
fn zero_loop(decoder: &mut Decoder<'_>, at: u64) -> Tail {
    // Each step decodes one instruction and checks it; the bytes running out
    // at any step leave the answer open.
    let mut next = || {
        let ins = decoder.decode();
        (decoder.last_error() != DecoderError::NoMoreBytes).then_some(ins)
    };
    let Some(add) = next() else {
        return Tail::Short;
    };
    let adds = matches!(
        add.code(),
        Code::Add_rm64_imm8 | Code::Add_rm64_imm32 | Code::Add_RAX_imm32
    ) && add.op0_kind() == OpKind::Register
        && add.op0_register() == Register::RAX
        && add.try_immediate(1).is_ok_and(|v| v == LINE);
    if !adds {
        return Tail::Not;
    }
    let Some(cmp) = next() else {
        return Tail::Short;
    };
    let limit = match cmp.code() {
        Code::Cmp_rm64_r64 | Code::Cmp_r64_rm64
            if cmp.op0_kind() == OpKind::Register
                && cmp.op1_kind() == OpKind::Register
                && cmp.op0_register() == Register::RAX
                && cmp.op1_register() != Register::RAX =>
        {
            gpr_number(cmp.op1_register())
        }
        _ => None,
    };
    let Some(limit) = limit else { return Tail::Not };
    let Some(jb) = next() else { return Tail::Short };
    if matches!(jb.code(), Code::Jb_rel8_64 | Code::Jb_rel32_64) && jb.near_branch_target() == at {
        Tail::Loop {
            limit,
            end: jb.next_ip(),
        }
    } else {
        Tail::Not
    }
}

/// A 64-bit general register's number in the encoding (RAX 0 to R15 15).
/// The title's second loop form ([`Loop2`]) from its `clzero` on, RAX the
/// line, `counter` and `limit` its registers' numbers, `end` the address
/// after its `jb`. The thread is left at the `clzero` or after the loop,
/// never between, so that the loop may be replaced meanwhile.
///
/// Where the counter is RAX's next line, as the loop's `mov` and `add` leave
/// it, the loop is the first form's with RAX one line behind: [`zero`] does
/// it, and the registers are made the second form's after.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn zero2(ctx: &mut CONTEXT, counter: usize, limit: usize, end: u64) -> bool {
    let (Some(c), Some(l)) = (gpr(ctx, counter).map(|r| *r), gpr(ctx, limit).map(|r| *r)) else {
        return false;
    };
    if ctx.Rax <= u64::MAX - LINE && c == ctx.Rax + LINE {
        // SAFETY: forwarded from the caller.
        if !unsafe { zero(ctx, l, end) } {
            return false;
        }
        let after = ctx.Rax;
        let done = ctx.Rip == end;
        let Some(r) = gpr(ctx, counter) else { return false };
        if done {
            *r = after;
            ctx.Rax = after - LINE;
        } else {
            *r = after.wrapping_add(LINE);
        }
        return true;
    }
    // Otherwise one iteration, as the processor runs it.
    let line = ctx.Rax & !(LINE - 1);
    if writable_end(line).is_none() && !patches() {
        return false;
    }
    // SAFETY: the line the title's instruction would zero; one Windows does
    // not say writable faults here as the title's own write would.
    unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
    ZEROED.fetch_add(LINE, Relaxed);
    ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | cmp_flags(c, l);
    if c < l {
        ctx.Rax = c;
        if let Some(r) = gpr(ctx, counter) {
            *r = c.wrapping_add(LINE);
        }
    } else {
        ctx.Rip = end;
    }
    true
}

fn gpr_number(reg: Register) -> Option<usize> {
    reg.is_gpr64().then(|| reg.number())
}

/// An XMM register's number, for the 16 a context holds.
fn xmm_number(reg: Register) -> Option<usize> {
    (reg.is_xmm() && reg.number() < 16).then(|| reg.number())
}

/// The mask of a field of this length (six bits; 0 means 64).
fn field_mask(len: u8) -> u64 {
    match len & 63 {
        0 => u64::MAX,
        n => (1 << n) - 1,
    }
}

/// `extrq`: the field of `value` at `index`, moved down to bit 0 and
/// zero-extended. A field that runs past bit 63 gives the bits up to 63.
fn extrq(value: u64, len: u8, index: u8) -> u64 {
    (value >> (index & 63)) & field_mask(len)
}

/// `insertq`: `dst` with its field at `index` replaced by the low bits of
/// `src`. The bits of a field that would run past bit 63 are dropped.
fn insertq(dst: u64, src: u64, len: u8, index: u8) -> u64 {
    let mask = field_mask(len);
    let at = index & 63;
    (dst & !(mask << at)) | ((src & mask) << at)
}

/// A field's length and index as a register holds them: bits 5:0 and 13:8
/// of the quadword (`extrq`'s source's low one, `insertq`'s source's high
/// one).
fn field_of(control: u64) -> (u8, u8) {
    ((control & 63) as u8, ((control >> 8) & 63) as u8)
}

/// The arithmetic flags of `cmp a, b` (of `a - b`).
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    let mut flags = 0;
    if a < b {
        flags |= CF;
    }
    if (r as u8).count_ones().is_multiple_of(2) {
        flags |= PF;
    }
    if (a ^ b ^ r) & 0x10 != 0 {
        flags |= AF;
    }
    if r == 0 {
        flags |= ZF;
    }
    if r >> 63 != 0 {
        flags |= SF;
    }
    if ((a ^ b) & (a ^ r)) >> 63 != 0 {
        flags |= OF;
    }
    flags
}

/// A stretch of the zeroing loop's iterations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    /// Iterations run, 1 or more.
    iterations: u64,
    /// RAX after them.
    rax: u64,
    /// The arithmetic flags of the last one's `cmp`.
    flags: u32,
    /// That `cmp` found RAX below the limit: the loop goes on.
    more: bool,
}

/// The loop's next iterations from `rax`, `max` (1 or more) at most, as the
/// processor runs them: iteration k zeroes the line of `rax + 64k`, then
/// compares `rax + 64(k + 1)` with `limit`, going on while it is below. The
/// lines zeroed are the `iterations` lines from `rax`'s.
fn zero_loop_run(rax: u64, limit: u64, max: u64) -> Run {
    let start = u128::from(rax);
    let line = u128::from(LINE);
    // The iteration whose `cmp` first finds RAX not below, counted without
    // wrapping. RAX cannot wrap before it (a wrap passes every limit), only
    // at it: then the wrapped value is compared, as the processor does, and
    // the loop may go on from there.
    let until_end = (u128::from(limit).saturating_sub(start))
        .div_ceil(line)
        .max(1);
    let iterations = until_end.min(u128::from(max.max(1)));
    let after = (start + line * iterations) as u64;
    Run {
        iterations: iterations as u64,
        rax: after,
        flags: cmp_flags(after, limit),
        more: after < limit,
    }
}

/// Writable regions Windows named, remembered by a thread.
#[derive(Debug, Clone, Copy)]
struct Regions {
    /// Start, end, answers left (0: the slot is empty).
    slots: [(u64, u64, u32); REGION_SLOTS],
    /// The slot the next region takes.
    next: usize,
}

impl Regions {
    const EMPTY: Regions = Regions {
        slots: [(0, 0, 0); REGION_SLOTS],
        next: 0,
    };

    /// The end of a remembered region that holds `at`; each answer is one of
    /// the region's [`REGION_USES`].
    fn find(&mut self, at: u64) -> Option<u64> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(start, end, uses)| *uses > 0 && *start <= at && at < *end)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn remember(&mut self, start: u64, end: u64) {
        let i = self
            .slots
            .iter()
            .position(|s| s.2 == 0)
            .unwrap_or(self.next % self.slots.len());
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (start, end, REGION_USES);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

/// Answers Windows gave a thread about the page after an instruction's: the
/// instruction's address, and whether that page is readable.
#[derive(Debug, Clone, Copy)]
struct Answers {
    slots: [Option<(u64, bool)>; 4],
    next: usize,
}

impl Answers {
    const EMPTY: Answers = Answers {
        slots: [None; 4],
        next: 0,
    };

    fn get(&self, at: u64) -> Option<bool> {
        self.slots
            .iter()
            .flatten()
            .find(|(a, _)| *a == at)
            .map(|(_, readable)| *readable)
    }

    fn put(&mut self, at: u64, readable: bool) {
        let i = self.next % self.slots.len();
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = Some((at, readable));
        }
        self.next = (i + 1) % self.slots.len();
    }
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct CachedDecoded {
    rip: u64,
    sig_len: u8,
    sig: [u8; CACHE_SIG_BYTES],
    decoded: Decoded,
}

#[cfg(windows)]
impl CachedDecoded {
    const EMPTY: Self = Self {
        rip: 0,
        sig_len: 0,
        sig: [0; CACHE_SIG_BYTES],
        decoded: Decoded {
            op: None,
            next: 0,
            short: false,
        },
    };
}

#[cfg(windows)]
struct DecodedCache {
    slots: [CachedDecoded; DECODED_SLOTS],
    next: usize,
}

#[cfg(windows)]
impl DecodedCache {
    const EMPTY: Self = Self {
        slots: [CachedDecoded::EMPTY; DECODED_SLOTS],
        next: 0,
    };

    fn get(&self, rip: u64) -> Option<(usize, &[u8], Decoded)> {
        self.slots
            .iter()
            .find(|slot| slot.sig_len != 0 && slot.rip == rip)
            .map(|slot| {
                let len = slot.sig_len as usize;
                (len, &slot.sig[..len], slot.decoded)
            })
    }

    fn insert(&mut self, rip: u64, sig_bytes: &[u8], decoded: Decoded) {
        if sig_bytes.is_empty() || sig_bytes.len() > CACHE_SIG_BYTES {
            return;
        }
        let idx = self
            .slots
            .iter()
            .position(|slot| slot.sig_len == 0 || slot.rip == rip)
            .unwrap_or(self.next % DECODED_SLOTS);
        let slot = &mut self.slots[idx];
        slot.rip = rip;
        slot.sig_len = sig_bytes.len() as u8;
        slot.sig[..sig_bytes.len()].copy_from_slice(sig_bytes);
        slot.decoded = decoded;
        self.next = (idx + 1) % DECODED_SLOTS;
    }
}

#[cfg(windows)]
thread_local! {
    static REGIONS: std::cell::RefCell<Regions> = const { std::cell::RefCell::new(Regions::EMPTY) };
    static ANSWERS: std::cell::RefCell<Answers> = const { std::cell::RefCell::new(Answers::EMPTY) };
    static DECODED_CACHE: std::cell::RefCell<DecodedCache> = const { std::cell::RefCell::new(DecodedCache::EMPTY) };
}

/// Exceptions handled (diagnostics).
#[cfg(windows)]
static EMULATED: AtomicU64 = AtomicU64::new(0);
/// Questions to Windows about memory (diagnostics).
#[cfg(windows)]
static QUERIES: AtomicU64 = AtomicU64::new(0);
/// Bytes the zeroing loops zeroed (diagnostics).
#[cfg(windows)]
static ZEROED: AtomicU64 = AtomicU64::new(0);
/// The kinds of [`Op`] logged once, by [`Op::kind`]'s bits.
#[cfg(windows)]
static LOGGED: AtomicU32 = AtomicU32::new(0);
/// A thread is replacing a `clwb` (see [`jump_over`]), a zeroing loop, a
/// wait or an `insertq` ([`insertq_thunk`]).
#[cfg(windows)]
static REPLACING: AtomicBool = AtomicBool::new(false);

/// Does the work of the instruction at `ctx.Rip` if it is one the console's
/// processor has and this one may lack. Returns -1
/// (`EXCEPTION_CONTINUE_EXECUTION`) when it did, `ctx` then holding the
/// state the instruction would have left; 0 when it did not, `ctx`
/// unchanged.
///
/// # Safety
/// `ctx` is the faulting thread's context, from the exception being dispatched.
#[cfg(windows)]
pub(crate) unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip;
    let mut bytes = [0u8; WINDOW];
    let room = (PAGE - (rip & (PAGE - 1))).min(WINDOW as u64) as usize;
    // SAFETY: `room` bytes from `Rip` stay inside its page, which the
    // processor fetched the instruction from.
    unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), room) };
    // A jump where a `clzero` faulted: another thread replaced the loop
    // after this one's processor had taken the old instruction. The thread
    // goes on at the same address, into the jump ([`loops`]).
    if bytes[0] == 0xe9 && patches() && loops::is_replaced(rip) {
        loops::LATE.fetch_add(1, Relaxed);
        return -1;
    }
    // A wait another thread replaced after this one's processor had taken
    // the old instruction: the thread goes on at the same address, into the
    // replacement ([`patch_wait`]). Those bytes never fault of themselves.
    if room >= 3 && is_wait_patch(&bytes) && patches_waits() {
        loops::LATE.fetch_add(1, Relaxed);
        return -1;
    }
    let mut avail = room;
    let cached = DECODED_CACHE
        .try_with(|cache| {
            let cache = cache.try_borrow().ok()?;
            let (sig_len, sig, decoded) = cache.get(rip)?;
            if sig_len > avail && avail < WINDOW && next_page_readable(rip) {
                // SAFETY: the rest of the window lies in the page after `Rip`'s,
                // which Windows said is readable.
                unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), WINDOW) };
                avail = WINDOW;
            }
            (sig_len <= avail && &bytes[..sig_len] == sig).then_some(decoded)
        })
        .ok()
        .flatten();
    let decoded = match cached {
        Some(decoded) => decoded,
        None => {
            let mut decoded = classify(bytes.get(..room).unwrap_or(&[]), rip);
            if decoded.short && room < WINDOW && next_page_readable(rip) {
                // SAFETY: the rest of the window lies in the page after `Rip`'s,
                // which Windows said is readable.
                unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), WINDOW) };
                avail = WINDOW;
                decoded = classify(&bytes, rip);
            }
            if let Some(op) = decoded.op
                && !matches!(op, Op::Clwb { .. } | Op::Replaced)
            {
                let span = decoded.next.saturating_sub(rip) as usize;
                let sig_len = if matches!(op, Op::ZeroLoop { .. }) {
                    span
                } else {
                    span.min(15)
                };
                if (1..=CACHE_SIG_BYTES).contains(&sig_len) && sig_len <= avail {
                    let _ = DECODED_CACHE.try_with(|cache| {
                        if let Ok(mut cache) = cache.try_borrow_mut() {
                            cache.insert(rip, &bytes[..sig_len], decoded);
                        }
                    });
                }
            }
            decoded
        }
    };
    // A lone `clzero` may be the title's second loop form, which begins
    // before it ([`Loop2`]); the whole loop is then done here at once.
    let loop2 = match decoded.op {
        // SAFETY: `rip` is the title's code, where the instruction faulted.
        Some(Op::Clzero { addr32: false }) => unsafe { loop2_at(rip) },
        _ => None,
    };
    let decoded = match loop2 {
        Some(l) => Decoded {
            op: Some(Op::ZeroLoop2 { counter: l.counter, limit: l.limit }),
            next: l.end,
            short: false,
        },
        None => decoded,
    };
    let Some(op) = decoded.op else {
        // An `insertq` this thread faulted on became a call meanwhile
        // ([`insertq_thunk`]): the thread goes on at the same address, into it.
        return if insertq_thunk::resumes(rip) { -1 } else { 0 };
    };
    // `monitorx` and `mwaitx` (no prefix) are replaced in the title's code
    // at their first fault by what their emulation below does (a no-op, a
    // pause); the thread then runs the same address again, now the
    // replacement. One not replaced is emulated this once.
    if let Some((old, new)) = wait_patch(op)
        && patches_waits()
        && bytes[..3] == old
        // SAFETY: `rip` is the title's code, where the instruction faulted.
        && unsafe { patch_wait(rip, old, new) }
    {
        return -1;
    }
    // An `insertq` with immediates becomes a call to a native thunk in the
    // title's code at its first fault ([`insertq_thunk`], in [`apply`]),
    // and is emulated this once.
    // The second loop form, as the first below.
    if let Some(l) = loop2
        && patches()
        && !loops::is_refused(rip)
    {
        // SAFETY: `rip` is the title's code, the loop decoded from it.
        match unsafe { patch_loop2(rip, &l) } {
            Ok(()) => return -1,
            Err(BUSY) => {}
            Err(reason) => loops::refused(rip, reason),
        }
    }
    // The zeroing loop is replaced in the title's code at its first fault,
    // before anything is done in software: the thread then runs the same
    // address again, now the jump to the loop's stub, its context as it
    // was. A loop refused stays and is done in software as before; one not
    // replaced because another thread is replacing just now is done in
    // software this once.
    if let Op::ZeroLoop { limit } = op
        && patches()
        && !loops::is_refused(rip)
    {
        // SAFETY: `rip` is the title's code, the loop decoded from `bytes`.
        match unsafe { patch_loop(rip, &bytes, limit, decoded.next) } {
            Ok(()) => return -1,
            Err(BUSY) => {}
            Err(reason) => loops::refused(rip, reason),
        }
    }
    // SAFETY: forwarded from the caller.
    if !unsafe { apply(ctx, op, decoded.next) } {
        return 0;
    }
    let (name, bit) = op.kind();
    if LOGGED.load(Relaxed) & bit == 0 && LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::debug!(
            at = format_args!("{rip:#x}"),
            "console instruction: emulating {name}"
        );
    }
    let count = EMULATED.fetch_add(1, Relaxed) + 1;
    rate::site(rip, name);
    rate::note(count);
    if count >= REPORT_FROM && count.is_power_of_two() {
        tracing::debug!(
            emulated = count,
            memory_queries = QUERIES.load(Relaxed),
            zeroed_mib = ZEROED.load(Relaxed) >> 20,
            "console instructions"
        );
    }
    -1
}

/// The exceptions handled a second and the bytes zeroed, said every 30 s
/// at info level: how much the trap costs a run, which says whether a
/// zeroing loop replaced in the title's code (bandaid's
/// `LARP_PATCH_CLZERO`, after darner) would be worth its risk. No lock and
/// no allocation on the path of every exception: a clock read and a compare.
#[cfg(windows)]
mod rate {
    use super::{EMULATED, ZEROED};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    const EVERY: u64 = 30;
    static START: OnceLock<Instant> = OnceLock::new();
    /// Seconds since `START` at which the next line is said; the counts then.
    static NEXT: AtomicU64 = AtomicU64::new(EVERY);
    static LAST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    /// The addresses that fault, each with its kind's name and its count:
    /// which instructions cost the run, said in the line below (the busiest
    /// few). A fixed table claimed with a compare-exchange; past it, `OTHER`.
    const SITES: usize = 64;
    static AT: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    static COUNT: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    static SAID: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    static NAME: [std::sync::OnceLock<&'static str>; SITES] = [const { std::sync::OnceLock::new() }; SITES];
    static OTHER: AtomicU64 = AtomicU64::new(0);

    pub(super) fn site(rip: u64, name: &'static str) {
        for i in 0..SITES {
            let at = AT[i].load(Relaxed);
            let mine = at == rip
                || (at == 0 && match AT[i].compare_exchange(0, rip, Relaxed, Relaxed) {
                    Ok(_) => true,
                    Err(other) => other == rip,
                });
            if mine {
                let _ = NAME[i].set(name);
                COUNT[i].fetch_add(1, Relaxed);
                return;
            }
        }
        OTHER.fetch_add(1, Relaxed);
    }

    /// The busiest sites since the last line: `kind@address=a second`.
    fn busiest(span: u64) -> String {
        let mut all: Vec<(u64, u64, &str)> = (0..SITES)
            .filter_map(|i| {
                let at = AT[i].load(Relaxed);
                let now = COUNT[i].load(Relaxed);
                let was = SAID[i].swap(now, Relaxed);
                (at != 0 && now > was).then(|| (now - was, at, NAME[i].get().copied().unwrap_or("?")))
            })
            .collect();
        all.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        let mut out = String::new();
        for (n, at, name) in all.iter().take(6) {
            out.push_str(&format!("{name}@{at:#x}={} ", n / span));
        }
        let other = OTHER.load(Relaxed);
        if other != 0 {
            out.push_str(&format!("beyond_table_total={other}"));
        }
        out
    }

    pub(super) fn note(count: u64) {
        let now = START.get_or_init(Instant::now).elapsed().as_secs();
        let next = NEXT.load(Relaxed);
        if now < next || NEXT.compare_exchange(next, now + EVERY, Relaxed, Relaxed).is_err() {
            return;
        }
        let zeroed = ZEROED.load(Relaxed);
        let span = (now + EVERY).saturating_sub(next).max(1);
        let (was, was_zeroed) = (LAST[0].swap(count, Relaxed), LAST[1].swap(zeroed, Relaxed));
        tracing::info!(
            per_s = (count - was) / span,
            zeroed_mib_per_s = ((zeroed - was_zeroed) >> 20) / span,
            total = EMULATED.load(Relaxed),
            loops_replaced = super::loops::count(&super::loops::REPLACED_N),
            loops_refused = super::loops::count(&super::loops::REFUSED_N),
            late = super::loops::LATE.load(Relaxed),
            through = super::loops::THROUGH.load(Relaxed),
            waits_replaced = super::WAITS_REPLACED.load(Relaxed),
            insertqs_native = super::insertq_thunk::native(),
            busiest = busiest(span).trim_end(),
            "console instructions done in software: exceptions a second and MiB zeroed a second since the last line; \
             zeroing loops replaced in the title's code (LARP_PATCH_CLZERO) and refused; insertq sites calling a \
             native thunk (LARP_PATCH_INSERTQ)"
        );
    }
}

/// Does `op`'s work on `ctx`, `next` the address after it. False when it
/// cannot be done (memory that may not be written), `ctx` then unchanged.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn apply(ctx: &mut CONTEXT, op: Op, next: u64) -> bool {
    match op {
        Op::Clzero { addr32 } => {
            let address = if addr32 {
                ctx.Rax & 0xffff_ffff
            } else {
                ctx.Rax
            };
            let line = address & !(LINE - 1);
            if writable_end(line).is_none() {
                return false;
            }
            // SAFETY: the line lies in a region Windows said is writable
            // (lines are aligned, regions are whole pages).
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
        }
        Op::ZeroLoop { limit } => {
            let Some(limit) = gpr(ctx, limit).map(|r| *r) else {
                return false;
            };
            // SAFETY: forwarded from the caller.
            return unsafe { zero(ctx, limit, next) };
        }
        Op::ZeroLoop2 { counter, limit } => {
            // SAFETY: forwarded from the caller.
            return unsafe { zero2(ctx, counter, limit, next) };
        }
        Op::Rdpru => {
            // MPERF and APERF; any other register reads as zero.
            let value = if ctx.Rcx as u32 <= 1 {
                let mut count = 0i64;
                // SAFETY: writes the counter to a local.
                unsafe { QueryPerformanceCounter(&mut count) };
                count as u64
            } else {
                0
            };
            ctx.Rax = value & 0xffff_ffff;
            ctx.Rdx = value >> 32;
        }
        Op::Rdpid { reg } => {
            // SAFETY: no arguments; reads the thread's processor number.
            let processor = unsafe { GetCurrentProcessorNumber() };
            let Some(r) = gpr(ctx, reg) else { return false };
            *r = u64::from(processor);
        }
        Op::Monitorx => {}
        Op::Mwaitx => std::hint::spin_loop(),
        Op::Clwb { plain } => {
            let len = next.saturating_sub(ctx.Rip) as usize;
            // SAFETY: the instruction's bytes, which the processor fetched.
            let replaced = unsafe { jump_over(ctx.Rip, len) };
            // One that stays faults at every execution, and the title
            // writes whole buffers back with a loop of them: the caller
            // does such a loop in one exception, so it is left to the
            // caller wherever the caller knows it: in its plain encoding,
            // with enough of the page left for the caller to read.
            if !replaced && plain && PAGE - (ctx.Rip & (PAGE - 1)) >= CALLER_READS {
                return false;
            }
        }
        Op::Extrq { dst, field } => {
            // SAFETY: an exception's context carries the XMM registers.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(src) => match xmm.get(src) {
                    Some(s) => field_of(s.Low),
                    None => return false,
                },
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: extrq(d.Low, len, index),
                High: 0,
            };
        }
        Op::Insertq { dst, src, field } => {
            if let Field::Immediate { len, index } = field {
                // SAFETY: the instruction the processor ran, ending at `next`.
                unsafe { insertq_thunk::patch(ctx.Rip, next, dst, src, len, index) };
            }
            // SAFETY: as above.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let Some(&s) = xmm.get(src) else { return false };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(_) => field_of(s.High as u64),
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: insertq(d.Low, s.Low, len, index),
                High: 0,
            };
        }
        Op::Replaced => return true,
    }
    ctx.Rip = next;
    true
}

/// The zeroing loop at `ctx.Rip`, `end` the address after its `jb`: runs
/// it to its end, region by region, or until a line that may not be written
/// or [`ZERO_BUDGET`]; then `Rip` stays at the `clzero` and the loop goes on
/// from there (with a fault of the processor's own at a line it may not
/// write). False when not even the first line may be written.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn zero(ctx: &mut CONTEXT, limit: u64, end: u64) -> bool {
    let mut rax = ctx.Rax;
    let mut flags = None;
    let mut zeroed = 0u64;
    let mut done = false;
    while zeroed < ZERO_BUDGET {
        let line = rax & !(LINE - 1);
        let Some(region_end) = writable_end(line) else {
            break;
        };
        let fits = region_end.saturating_sub(line) / LINE;
        let run = zero_loop_run(rax, limit, fits.min((ZERO_BUDGET - zeroed) / LINE));
        let bytes = run.iterations * LINE;
        // SAFETY: `run.iterations` lines from `line`'s, which fit in the
        // writable region that holds it.
        unsafe { std::ptr::write_bytes(line as *mut u8, 0, bytes as usize) };
        zeroed += bytes;
        rax = run.rax;
        flags = Some(run.flags);
        if !run.more {
            done = true;
            break;
        }
    }
    let Some(flags) = flags else {
        if !patches() {
            return false;
        }
        // The first line may not be writable as Windows says it (a page the
        // layer watches, or one committed at its first touch). The older
        // path (`crash::emulate_amd_only`) zeroes it through the page's own
        // fault and leaves the thread after the `clzero`, at the loop's
        // `add`: inside the five bytes another thread may replace meanwhile.
        // So the same write is made here and the iteration finished: the
        // thread goes on at the `clzero` or after the loop, never between.
        let line = ctx.Rax & !(LINE - 1);
        // SAFETY: the line the title's instruction would zero; a page that
        // may not be written raises its own fault here, which the layer's
        // page handlers answer as they answer the title's own writes (or
        // none does, and the title's write would have failed the same).
        unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
        let run = zero_loop_run(ctx.Rax, limit, 1);
        ZEROED.fetch_add(LINE, Relaxed);
        loops::THROUGH.fetch_add(1, Relaxed);
        ctx.Rax = run.rax;
        ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | run.flags;
        if !run.more {
            ctx.Rip = end;
        }
        return true;
    };
    ZEROED.fetch_add(zeroed, Relaxed);
    ctx.Rax = rax;
    ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | flags;
    if done {
        ctx.Rip = end;
    }
    true
}

/// The general register of this number in `ctx`.
#[cfg(windows)]
fn gpr(ctx: &mut CONTEXT, number: usize) -> Option<&mut u64> {
    Some(match number {
        0 => &mut ctx.Rax,
        1 => &mut ctx.Rcx,
        2 => &mut ctx.Rdx,
        3 => &mut ctx.Rbx,
        4 => &mut ctx.Rsp,
        5 => &mut ctx.Rbp,
        6 => &mut ctx.Rsi,
        7 => &mut ctx.Rdi,
        8 => &mut ctx.R8,
        9 => &mut ctx.R9,
        10 => &mut ctx.R10,
        11 => &mut ctx.R11,
        12 => &mut ctx.R12,
        13 => &mut ctx.R13,
        14 => &mut ctx.R14,
        15 => &mut ctx.R15,
        _ => return None,
    })
}

/// What Windows says of the region that holds `at`.
#[cfg(windows)]
fn query(at: u64) -> Option<MEMORY_BASIC_INFORMATION> {
    QUERIES.fetch_add(1, Relaxed);
    // SAFETY: the structure is plain data, which VirtualQuery fills.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: asks about an address, any address, into a local.
    (unsafe { VirtualQuery(at as *const _, &mut info, size) } != 0).then_some(info)
}

/// The end of the writable region that holds `at`, or None if `at` may not
/// be written. Writable: committed, read-write or execute-read-write (a
/// caching modifier aside; a guard page is not). Asks Windows only when the
/// thread remembers no such region.
#[cfg(windows)]
fn writable_end(at: u64) -> Option<u64> {
    let remembered = REGIONS.try_with(|r| r.try_borrow_mut().ok()?.find(at));
    if let Ok(Some(end)) = remembered {
        return Some(end);
    }
    let info = query(at)?;
    let protect = info.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE);
    if info.State != MEM_COMMIT || (protect != PAGE_READWRITE && protect != PAGE_EXECUTE_READWRITE)
    {
        return None;
    }
    let start = info.BaseAddress as u64;
    let end = start.saturating_add(info.RegionSize as u64);
    let _ = REGIONS.try_with(|r| {
        if let Ok(mut regions) = r.try_borrow_mut() {
            regions.remember(start, end);
        }
    });
    Some(end)
}

/// Whether the page after the one holding `rip` is readable, asked once per
/// address and thread.
#[cfg(windows)]
fn next_page_readable(rip: u64) -> bool {
    if let Ok(Some(readable)) = ANSWERS.try_with(|a| a.try_borrow().ok()?.get(rip)) {
        return readable;
    }
    let page = (rip & !(PAGE - 1)).wrapping_add(PAGE);
    let readable = query(page).is_some_and(|info| {
        let readable = [
            PAGE_READONLY,
            PAGE_READWRITE,
            PAGE_WRITECOPY,
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY,
        ];
        info.State == MEM_COMMIT
            && info.Protect & PAGE_GUARD == 0
            && readable.contains(&(info.Protect & 0xff))
    });
    let _ = ANSWERS.try_with(|a| {
        if let Ok(mut answers) = a.try_borrow_mut() {
            answers.put(rip, readable);
        }
    });
    readable
}

/// Puts a short jump to the next instruction over the first two bytes of
/// the `len`-byte instruction at `at`, so that a `clwb` there does not fault
/// again. Another thread may be running the same code, so the two bytes
/// change in one atomic store, which it sees whole or not at all (one that
/// faulted before it finds the jump and resumes: [`Op::Replaced`]); that
/// needs them inside one aligned 8-byte word, as they are at seven addresses
/// of eight. One thread replaces at a time, so that each gives the page back
/// the protection it found. False where any of this cannot be had: the
/// instruction is as it was.
///
/// # Safety
/// `len` bytes at `at` are code of the process.
#[cfg(windows)]
unsafe fn jump_over(at: u64, len: usize) -> bool {
    let word = at & !7;
    let shift = 8 * (at - word);
    // `EB rel8`: the displacement counts from the jump's end.
    let Some(Ok(displacement)) = len.checked_sub(2).map(i8::try_from) else {
        return false;
    };
    if shift > 48 {
        return false;
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let jump = (0xeb | u64::from(displacement as u8) << 8) << shift;
    let mask = 0xffff << shift;
    let mut old = 0;
    // SAFETY: an aligned word of code, made writable while it changes and
    // given its protection back; the store is atomic, so a thread running
    // the code sees the old instruction or the jump.
    let replaced = unsafe {
        let writable = VirtualProtect(word as *const _, 8, PAGE_EXECUTE_READWRITE, &mut old) != 0;
        if writable {
            let cell = AtomicU64::from_ptr(word as *mut u64);
            let _ = cell.fetch_update(Relaxed, Relaxed, |v| Some((v & !mask) | jump));
            VirtualProtect(word as *const _, 8, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, 2);
        }
        writable
    };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    replaced
}

// ---- The zeroing loop replaced in the title's code (`LARP_PATCH_CLZERO`) ----
//
// On a processor without `clzero` the title's zeroing loops raise some 60,000
// exceptions a second in play (measured on a Core Ultra 7 270K Plus), each a
// trip through the kernel's dispatch, even though [`zero`] does a whole loop
// per exception. Here a loop is replaced at its first fault by a jump over
// its first five bytes to a stub of ours near the code, which does what the
// loop does with plain stores; the loop never faults again.
//
// The idea and its shape are darner's (`darner-loader`'s `console_insn.rs`:
// `patch_clzero`, `clzero_stub`); re-implemented here after dasidk's bandaid
// 1.0.7 (`console_insn.rs`, `LARP_PATCH_CLZERO=1`, GPL-3.0-or-later): the same
// one loop form, stub, word-atomic store and refusals. The tables are our own
// ([`loops`]); bandaid keeps them in its tracing crate. Ours is on by default.
//
// What makes it safe while other threads run the same code:
//   - The five bytes change in one atomic store (an aligned 8-byte word, or a
//     16-byte one with `cmpxchg16b`), so a processor takes the old `clzero`
//     or the jump whole; a loop whose five bytes cross such a word is refused.
//   - A thread that had taken the old `clzero` faults, finds the jump at its
//     address and the address in the table, and goes on into the jump.
//   - A thread inside the loop is at its `cmp` or `jb`, whose bytes do not
//     change, or at the `clzero`. It is never at the `add` (whose first two
//     bytes are under the jump): this processor cannot run a `clzero`, so a
//     thread gets past one only through [`emulate`], which with the switch on
//     leaves it at the `clzero` or after the loop ([`zero`]). The one
//     assumption: no other code of the title's jumps to the loop's `add`.
//   - One thread replaces at a time ([`REPLACING`], shared with
//     [`jump_over`]), so each gives a page back the protection it found, and
//     the stub is whole before the jump points at it.
//
// The stub's stores are the title's own writes as far as the layer's page
// handlers go: they key on the address written. The stub pushes one register
// and has no unwind data, as any code the title makes itself.

/// [`patch_loop`]'s answer when another thread is replacing just now: not a refusal.
#[cfg(windows)]
const BUSY: u64 = 0;
/// The bytes of the loop.
const LOOP_LEN: usize = 12;
/// A stub's room, and its code's length.
#[cfg(windows)]
const STUB_ROOM: u64 = 128;
const STUB_LEN: usize = 86;
/// A region of stubs, and how many regions (one serves the code within 2 GB of it).
#[cfg(windows)]
const STUB_REGION: u64 = 0x1_0000;
#[cfg(windows)]
const STUB_REGIONS: usize = 8;
/// How far a jump of 32 bits reaches, with room for the stub's and the loop's lengths.
const REACH: u64 = 0x7fff_0000;

/// The regions of stubs: base, stubs used. Written by the holder of [`REPLACING`].
#[cfg(windows)]
static STUBS: [[AtomicU64; 2]; STUB_REGIONS] = [const { [const { AtomicU64::new(0) }; 2] }; STUB_REGIONS];

/// Whether the title's zeroing loops are replaced in its code:
/// `LARP_PATCH_CLZERO`, on unless `0` or `off`. Read first by [`init`],
/// outside any exception handler.
#[cfg(windows)]
fn patches() -> bool {
    static ON: AtomicU32 = AtomicU32::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let off = std::env::var("LARP_PATCH_CLZERO").is_ok_and(|v| matches!(v.trim(), "0" | "off"));
            ON.store(if off { 1 } else { 2 }, Relaxed);
            !off
        }
    }
}

/// Reads this file's switches before the title runs (an exception handler
/// should not be the first to ask the environment), and says them.
#[cfg(windows)]
pub(crate) fn init() {
    if patches() {
        tracing::info!(
            "console instructions: the title's zeroing loops (clzero / add rax, 40h / cmp rax, register / jb) are \
             replaced in its code at their first fault by a jump to a stub that zeroes with plain stores \
             (LARP_PATCH_CLZERO; =0 off; 16-byte compare-exchange {}); only a processor without clzero gets there",
            if std::is_x86_feature_detected!("cmpxchg16b") { "there" } else { "not there: only loops inside one 8-byte word" }
        );
    } else {
        tracing::info!("console instructions: zeroing loops are done in software at every fault (LARP_PATCH_CLZERO=0)");
    }
    if insertq_thunk::configure() {
        tracing::info!(
            "console instructions: each insertq with immediates becomes, in the title's code at its first fault, a \
             call to a native SSE2 thunk (LARP_PATCH_INSERTQ; =0 off; from larpcity/larp \
             #5559 and #5616); only a processor without SSE4a gets there"
        );
    } else {
        tracing::info!("console instructions: insertq is done in software at every fault (LARP_PATCH_INSERTQ=0)");
    }
    if patches_waits() {
        tracing::info!(
            "console instructions: the title's monitorx and mwaitx are replaced in its code at their first fault by a \
             3-byte no-op and a pause, what their emulation does (LARP_PATCH_WAITS; =0 off; from DILIH via bandaid)"
        );
    }
}

/// The loops replaced and refused, by address: fixed tables, appended under
/// [`REPLACING`] (replaced) or with an atomic add (refused), read without a
/// lock in the exception path.
#[cfg(windows)]
mod loops {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    const ROOM: usize = 1024;
    static REPLACED: [AtomicU64; ROOM] = [const { AtomicU64::new(0) }; ROOM];
    pub(super) static REPLACED_N: AtomicU64 = AtomicU64::new(0);
    static REFUSED: [AtomicU64; ROOM] = [const { AtomicU64::new(0) }; ROOM];
    pub(super) static REFUSED_N: AtomicU64 = AtomicU64::new(0);
    /// Threads that faulted on a `clzero` just replaced.
    pub(super) static LATE: AtomicU64 = AtomicU64::new(0);
    /// Iterations done one line at a time where the first line was not said writable.
    pub(super) static THROUGH: AtomicU64 = AtomicU64::new(0);
    /// What each refusal number means (logged once each).
    const REASONS: [&str; 8] = [
        "busy",
        "not the one form",
        "its limit is the stack pointer",
        "its five bytes cross an aligned word",
        "no stub room within a jump's reach",
        "the table is full",
        "the code page could not be made writable",
        "its bytes changed meanwhile",
    ];
    static TOLD: AtomicU32 = AtomicU32::new(0);

    pub(super) fn count(n: &AtomicU64) -> u64 {
        n.load(Relaxed).min(ROOM as u64)
    }

    fn holds(table: &[AtomicU64; ROOM], n: &AtomicU64, at: u64) -> bool {
        table[..count(n) as usize].iter().any(|a| a.load(Relaxed) == at)
    }

    pub(super) fn is_replaced(at: u64) -> bool {
        holds(&REPLACED, &REPLACED_N, at)
    }

    pub(super) fn is_refused(at: u64) -> bool {
        holds(&REFUSED, &REFUSED_N, at)
    }

    pub(super) fn room() -> bool {
        REPLACED_N.load(Relaxed) < ROOM as u64
    }

    /// The loop at `at` now jumps to `stub` (the caller holds `REPLACING`).
    pub(super) fn replaced(at: u64, stub: u64, what: &'static str) {
        let n = REPLACED_N.load(Relaxed);
        if n as usize >= ROOM {
            return;
        }
        REPLACED[n as usize].store(at, Relaxed);
        REPLACED_N.store(n + 1, Relaxed);
        if n < 8 || (n + 1).is_power_of_two() {
            tracing::info!(
                at = format_args!("{at:#x}"),
                stub = format_args!("{stub:#x}"),
                replaced = n + 1,
                "console instructions: {what} replaced in the title's code"
            );
        }
    }

    /// The loop at `at` is left as it is, for `reason`.
    pub(super) fn refused(at: u64, reason: u64) {
        let n = REFUSED_N.fetch_add(1, Relaxed);
        if (n as usize) < ROOM {
            REFUSED[n as usize].store(at, Relaxed);
        }
        let bit = 1u32 << reason.min(31);
        if TOLD.fetch_or(bit, Relaxed) & bit == 0 {
            tracing::info!(
                at = format_args!("{at:#x}"),
                reason = REASONS.get(reason as usize).copied().unwrap_or("?"),
                "console instructions: a site left as it is (done in software at each fault; logged once a reason)"
            );
        }
    }
}

/// Whether the twelve bytes are the loop in the one form replaced: `0f 01 fc`
/// (`clzero`), `48 83 c0 40` (`add rax, 40h`), a `cmp` of RAX with another
/// register in three bytes, `72 f4` (`jb` back to the `clzero`). The `cmp`'s
/// three bytes, or None.
fn loop_form(bytes: &[u8]) -> Option<[u8; 3]> {
    let bytes = bytes.get(..LOOP_LEN)?;
    if bytes[..7] != [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40] || bytes[10..] != [0x72, 0xf4] {
        return None;
    }
    let cmp = [bytes[7], bytes[8], bytes[9]];
    // REX.W without REX.X, `cmp r/m64, r64` or `cmp r64, r/m64`, register to register.
    let form = cmp[0] & 0xf8 == 0x48 && cmp[0] & 0x02 == 0 && matches!(cmp[1], 0x39 | 0x3b) && cmp[2] & 0xc0 == 0xc0;
    form.then_some(cmp)
}

/// The stub for the loop at `at` whose `cmp` is these three bytes and whose
/// limit is general register `limit`, as it stands at `stub`: what the loop
/// does from its `clzero` on.
///
/// ```text
///         push S              ; S: rcx, or rdx where the limit is rcx
/// again:  mov  S, rax
///         and  S, -64         ; the line RAX lies in, as clzero takes it
///         mov  qword [S], 0   ; ... eight stores, the line
///         add  rax, 40h
///         cmp  rax, limit     ; the title's own bytes
///         jb   again
///         pop  S              ; (leaves the flags of the cmp, as the loop does)
///         jmp  at + 12
/// ```
///
/// None where it cannot stand: the limit is the stack pointer (the push would
/// move it under the `cmp`), or the stub is out of a jump's reach.
fn stub_code(at: u64, stub: u64, cmp: [u8; 3], limit: usize) -> Option<[u8; STUB_LEN]> {
    if limit == 4 || limit > 15 || at.abs_diff(stub) > REACH {
        return None;
    }
    let s: u8 = if limit == 1 { 2 } else { 1 };
    let mut code = [0u8; STUB_LEN];
    let mut n = 0;
    let mut put = |bytes: &[u8]| {
        for &b in bytes {
            if let Some(slot) = code.get_mut(n) {
                *slot = b;
            }
            n += 1;
        }
    };
    put(&[0x50 + s]); // push S
    put(&[0x48, 0x89, 0xc0 | s]); // mov S, rax
    put(&[0x48, 0x83, 0xe0 | s, 0xc0]); // and S, -64
    put(&[0x48, 0xc7, s, 0, 0, 0, 0]); // mov qword [S], 0
    for k in 1..8u8 {
        put(&[0x48, 0xc7, 0x40 | s, 8 * k, 0, 0, 0, 0]); // mov qword [S + 8k], 0
    }
    put(&[0x48, 0x83, 0xc0, 0x40]); // add rax, 40h
    put(&cmp);
    // `jb again`: from the end of these two bytes back to offset 1.
    let back = 1i64 - (1 + 3 + 4 + 7 + 7 * 8 + 4 + 3 + 2);
    put(&[0x72, back as i8 as u8]);
    put(&[0x58 + s]); // pop S
    let to = (at.wrapping_add(LOOP_LEN as u64)).wrapping_sub(stub.wrapping_add(STUB_LEN as u64)) as i64;
    let to = i32::try_from(to).ok()?;
    put(&[0xe9]);
    put(&to.to_le_bytes());
    (n == STUB_LEN).then_some(code)
}

/// The five bytes that jump from `at` to `stub`.
fn jump_to(at: u64, stub: u64) -> Option<[u8; 5]> {
    let to = i32::try_from(stub.wrapping_sub(at.wrapping_add(5)) as i64).ok()?;
    let d = to.to_le_bytes();
    Some([0xe9, d[0], d[1], d[2], d[3]])
}

/// Room for one more stub within reach of `at`: in a region there is, or a
/// new one made as near as the address space gives it (asked for megabyte by
/// megabyte, below and above the code).
///
/// # Safety
/// The caller holds [`REPLACING`].
#[cfg(windows)]
unsafe fn stub_room(at: u64) -> Option<u64> {
    let per = STUB_REGION / STUB_ROOM;
    let mut free = None;
    for (i, region) in STUBS.iter().enumerate() {
        let base = region[0].load(Relaxed);
        if base == 0 {
            free = free.or(Some(i));
            continue;
        }
        let used = region[1].load(Relaxed);
        if used < per && at.abs_diff(base) < REACH - STUB_REGION {
            region[1].store(used + 1, Relaxed);
            return Some(base + used * STUB_ROOM);
        }
    }
    let region = STUBS.get(free?)?;
    let near = at & !(STUB_REGION - 1);
    for k in 1..(REACH - STUB_REGION) >> 20 {
        for want in [near.checked_sub(k << 20), near.checked_add(k << 20)].into_iter().flatten() {
            // SAFETY: asks for a region of the process's own at an address; one in use fails.
            let got = unsafe {
                VirtualAlloc(want as *const _, STUB_REGION as usize, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE)
            } as u64;
            if got != 0 {
                region[1].store(1, Relaxed);
                region[0].store(got, Relaxed);
                return Some(got);
            }
        }
    }
    None
}

/// One compare-exchange of the 16-byte word at `word`.
///
/// # Safety
/// `word` is aligned to 16 bytes and writable, and the processor has `cmpxchg16b`.
#[cfg(windows)]
#[target_feature(enable = "cmpxchg16b")]
unsafe fn swap16(word: *mut u128, old: u128, new: u128) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    // SAFETY: the caller's.
    unsafe { std::arch::x86_64::cmpxchg16b(word, old, new, SeqCst, SeqCst) == old }
}

/// Replaces the zeroing loop at `at` (`bytes` read from it, `limit` its limit
/// register's number, `end` the address after its `jb`) by a jump to a stub
/// of its own. `Err(BUSY)`: another thread is replacing, nothing was done;
/// any other `Err`: refused for the reason of that number ([`loops`]), the
/// code as it was.
///
/// # Safety
/// `at` is code of the process, at least [`LOOP_LEN`] bytes of it, and no
/// thread can be at the loop's `add` (see the notes above).
#[cfg(windows)]
unsafe fn patch_loop(at: u64, bytes: &[u8], limit: usize, end: u64) -> Result<(), u64> {
    let Some(cmp) = loop_form(bytes).filter(|_| end == at.wrapping_add(LOOP_LEN as u64)) else {
        return Err(1);
    };
    if limit == 4 {
        return Err(2);
    }
    // The five bytes in one aligned word: 8 bytes, or 16 where the processor exchanges those.
    let narrow = (at & 7) + 5 <= 8;
    if !narrow && ((at & 15) + 5 > 16 || !std::is_x86_feature_detected!("cmpxchg16b")) {
        return Err(3);
    }
    if !loops::room() {
        return Err(5);
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return Err(BUSY);
    }
    // SAFETY: the flag is held; the rest as the caller's.
    let done = unsafe { patch_loop_held(at, cmp, limit, narrow) };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    done
}

/// [`patch_loop`] with [`REPLACING`] held.
///
/// # Safety
/// As [`patch_loop`], and the caller holds [`REPLACING`].
#[cfg(windows)]
unsafe fn patch_loop_held(at: u64, cmp: [u8; 3], limit: usize, narrow: bool) -> Result<(), u64> {
    let make = |stub: u64, room: &mut [u8; STUB_ROOM as usize]| {
        let code = stub_code(at, stub, cmp, limit)?;
        room[..STUB_LEN].copy_from_slice(&code);
        Some(STUB_LEN)
    };
    // SAFETY: as the caller's.
    unsafe { install(at, narrow, [0x0f, 0x01, 0xfc, 0x48, 0x83], &make, "a zeroing loop") }
}

// ---- The title's second zeroing-loop form ----
//
// The title's memset (RVA 0x4E8AA70 of the retail image) has, besides the
// six loops of the first form, four of a second, whose counter is not RAX:
//
// ```text
// head:  mov rax, rA       ; 3 bytes
//        add rA, 40h       ; 4 bytes
// at:    clzero rax        ; 0f 01 fc   <- faults here
//        cmp rA, rB        ; 3 bytes
//        jb  head          ; 72 f1
// ```
//
// Seen as a lone `clzero`, each pass faulted and zeroed one line. Now the
// whole loop is done per exception ([`zero2`]) and, as the first form, the
// loop is replaced in the title's code at its first fault ([`patch_loop2`]):
// the five bytes at `at` (the `clzero` and the `cmp`'s first two) become a
// jump to a stub that runs the loop from the `clzero` on. A thread is never
// at the `cmp` or `jb`: it gets past the `clzero` only through [`emulate`],
// which leaves it at the `clzero` or after the loop. No other code of the
// title's branches into these bytes (checked over the whole image's code
// for the retail build: each loop is reached only from its own `jb`).
// Ours; the shape follows the first form's, after darner and bandaid.

/// The second loop form, read around the `clzero` at the address it was read at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Loop2 {
    /// rA and rB: general registers' numbers.
    counter: usize,
    limit: usize,
    /// The address after the `jb`.
    end: u64,
    /// The title's own `mov`, `add` and `cmp`, copied into the stub.
    mov: [u8; 3],
    add: [u8; 4],
    cmp: [u8; 3],
}

/// The stub's length for the second form.
const STUB2_LEN: usize = 91;

/// Whether the seven bytes before the `clzero` at `at` and the eight from it
/// are the second loop form: what it is, or None.
fn loop2_form(before: &[u8; 7], after: &[u8; 8], at: u64) -> Option<Loop2> {
    let head = at.checked_sub(7)?;
    let reg = |ins: &iced_x86::Instruction, i: u32| (ins.op_kind(i) == OpKind::Register).then(|| ins.op_register(i));
    let mut d = Decoder::with_ip(64, before, head, DecoderOptions::NONE);
    let mov = d.decode();
    let add = d.decode();
    let counter = match mov.code() {
        Code::Mov_rm64_r64 | Code::Mov_r64_rm64 if mov.len() == 3 && reg(&mov, 0) == Some(Register::RAX) => reg(&mov, 1)?,
        _ => return None,
    };
    if matches!(counter, Register::RAX | Register::RSP) {
        return None;
    }
    let adds = add.code() == Code::Add_rm64_imm8
        && add.len() == 4
        && reg(&add, 0) == Some(counter)
        && add.try_immediate(1).is_ok_and(|v| v == LINE)
        && add.next_ip() == at;
    if !adds {
        return None;
    }
    let mut d = Decoder::with_ip(64, after, at, DecoderOptions::NONE);
    let clzero = d.decode();
    if clzero.code() != Code::Clzeroq || clzero.len() != 3 {
        return None;
    }
    let cmp = d.decode();
    let limit = match cmp.code() {
        Code::Cmp_rm64_r64 | Code::Cmp_r64_rm64 if cmp.len() == 3 && reg(&cmp, 0) == Some(counter) => reg(&cmp, 1)?,
        _ => return None,
    };
    if matches!(limit, Register::RAX | Register::RSP) || limit == counter {
        return None;
    }
    let jb = d.decode();
    if jb.code() != Code::Jb_rel8_64 || jb.near_branch_target() != head {
        return None;
    }
    Some(Loop2 {
        counter: gpr_number(counter)?,
        limit: gpr_number(limit)?,
        end: jb.next_ip(),
        mov: [before[0], before[1], before[2]],
        add: [before[3], before[4], before[5], before[6]],
        cmp: [after[3], after[4], after[5]],
    })
}

/// The second loop form around the `clzero` at `rip`, read from the title's
/// code. Only where all fifteen bytes lie in `rip`'s page, so that the
/// answer for an address never changes.
///
/// # Safety
/// `rip` is code of the process, in a page that can be read.
#[cfg(windows)]
unsafe fn loop2_at(rip: u64) -> Option<Loop2> {
    let offset = rip & (PAGE - 1);
    if offset < 7 || offset + 8 > PAGE {
        return None;
    }
    let mut before = [0u8; 7];
    let mut after = [0u8; 8];
    // SAFETY: both stay inside `rip`'s page, which the processor fetched from.
    unsafe {
        std::ptr::copy_nonoverlapping((rip - 7) as *const u8, before.as_mut_ptr(), 7);
        std::ptr::copy_nonoverlapping(rip as *const u8, after.as_mut_ptr(), 8);
    }
    loop2_form(&before, &after, rip)
}

/// The stub for the second form's loop at `at`, as it stands at `stub`:
///
/// ```text
///         push S              ; S: rcx, rdx, rbx, rsi or rdi, not rA or rB
/// again:  mov  S, rax
///         and  S, -64         ; the line RAX lies in, as clzero takes it
///         mov  qword [S], 0   ; ... eight stores, the line
///         cmp  rA, rB         ; the title's own bytes
///         jae  done
///         mov  rax, rA        ; the title's own bytes
///         add  rA, 40h        ; the title's own bytes
///         jmp  again
/// done:   pop  S              ; (leaves the flags of the cmp, as the loop does)
///         jmp  at + 8
/// ```
fn stub_code2(at: u64, stub: u64, l: &Loop2) -> Option<[u8; STUB2_LEN]> {
    if l.counter == 4 || l.limit == 4 || l.counter > 15 || l.limit > 15 || at.abs_diff(stub) > REACH {
        return None;
    }
    let s = [1u8, 2, 3, 6, 7].into_iter().find(|&r| usize::from(r) != l.counter && usize::from(r) != l.limit)?;
    let mut code = [0u8; STUB2_LEN];
    let mut n = 0;
    let mut put = |bytes: &[u8]| {
        for &b in bytes {
            if let Some(slot) = code.get_mut(n) {
                *slot = b;
            }
            n += 1;
        }
    };
    const AGAIN: i64 = 1;
    const JAE_END: i64 = 1 + 3 + 4 + 7 + 7 * 8 + 3 + 2;
    const DONE: i64 = JAE_END + 3 + 4 + 2;
    put(&[0x50 + s]); // push S
    put(&[0x48, 0x89, 0xc0 | s]); // mov S, rax
    put(&[0x48, 0x83, 0xe0 | s, 0xc0]); // and S, -64
    put(&[0x48, 0xc7, s, 0, 0, 0, 0]); // mov qword [S], 0
    for k in 1..8u8 {
        put(&[0x48, 0xc7, 0x40 | s, 8 * k, 0, 0, 0, 0]); // mov qword [S + 8k], 0
    }
    put(&l.cmp);
    put(&[0x73, (DONE - JAE_END) as i8 as u8]); // jae done
    put(&l.mov);
    put(&l.add);
    put(&[0xeb, (AGAIN - DONE) as i8 as u8]); // jmp again
    put(&[0x58 + s]); // pop S
    let to = l.end.wrapping_sub(stub.wrapping_add(STUB2_LEN as u64)) as i64;
    put(&[0xe9]);
    put(&i32::try_from(to).ok()?.to_le_bytes());
    (n == STUB2_LEN).then_some(code)
}

/// Replaces the second form's loop at `at` by a jump to a stub of its own;
/// the answers as [`patch_loop`]'s.
///
/// # Safety
/// As [`patch_loop`].
#[cfg(windows)]
unsafe fn patch_loop2(at: u64, l: &Loop2) -> Result<(), u64> {
    if l.end != at.wrapping_add(8) {
        return Err(1);
    }
    if l.counter == 4 || l.limit == 4 {
        return Err(2);
    }
    let narrow = (at & 7) + 5 <= 8;
    if !narrow && ((at & 15) + 5 > 16 || !std::is_x86_feature_detected!("cmpxchg16b")) {
        return Err(3);
    }
    if !loops::room() {
        return Err(5);
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return Err(BUSY);
    }
    let old = [0x0f, 0x01, 0xfc, l.cmp[0], l.cmp[1]];
    let make = |stub: u64, room: &mut [u8; STUB_ROOM as usize]| {
        let code = stub_code2(at, stub, l)?;
        room[..STUB2_LEN].copy_from_slice(&code);
        Some(STUB2_LEN)
    };
    // SAFETY: the flag is held; the rest as the caller's.
    let done = unsafe { install(at, narrow, old, &make, "a zeroing loop (second form)") };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    done
}

/// With [`REPLACING`] held: a stub near `at` made by `make` (given its
/// address and its room; the length written), then the five bytes `old` at
/// `at` exchanged for the jump to it.
///
/// # Safety
/// `at` is code of the process, and no thread can be inside its five bytes
/// but at their start; the caller holds [`REPLACING`].
#[cfg(windows)]
unsafe fn install(
    at: u64,
    narrow: bool,
    old: [u8; 5],
    make: &dyn Fn(u64, &mut [u8; STUB_ROOM as usize]) -> Option<usize>,
    what: &'static str,
) -> Result<(), u64> {
    // A loop another thread replaced just before this one took the flag:
    // the thread runs the address again and takes the jump.
    if loops::is_replaced(at) {
        return Ok(());
    }
    // SAFETY: the flag is held.
    let Some(stub) = (unsafe { stub_room(at) }) else {
        return Err(4);
    };
    let mut room = [0u8; STUB_ROOM as usize];
    let (Some(len), Some(jump)) = (make(stub, &mut room), jump_to(at, stub)) else {
        return Err(4);
    };
    // SAFETY: the stub's room is ours, writable, and no thread runs it before the jump below.
    unsafe { std::ptr::copy_nonoverlapping(room.as_ptr(), stub as *mut u8, len) };
    let word = if narrow { at & !7 } else { at & !15 };
    let size = if narrow { 8 } else { 16 };
    let shift = 8 * (at - word) as u32;
    let wide = |b: [u8; 5]| b.iter().enumerate().fold(0u128, |w, (i, &x)| w | u128::from(x) << (8 * i));
    let mask = 0xff_ffff_ffffu128 << shift;
    let mut protection = 0;
    // SAFETY: an aligned word of code, made writable while it changes and
    // given its protection back; the exchange is atomic, so a thread running
    // the code takes the old instruction or the jump, and it fails if the
    // bytes are not the old ones any more.
    unsafe {
        if VirtualProtect(word as *const _, size, PAGE_EXECUTE_READWRITE, &mut protection) == 0 {
            return Err(6);
        }
        let swapped = if narrow {
            let cell = AtomicU64::from_ptr(word as *mut u64);
            let was = cell.load(Relaxed);
            u128::from(was) & mask == wide(old) << shift
                && cell
                    .compare_exchange(was, ((u128::from(was) & !mask) | wide(jump) << shift) as u64, Relaxed, Relaxed)
                    .is_ok()
        } else {
            let was = (word as *const u128).read_volatile();
            was & mask == wide(old) << shift && swap16(word as *mut u128, was, (was & !mask) | wide(jump) << shift)
        };
        VirtualProtect(word as *const _, size, protection, &mut protection);
        if !swapped {
            return Err(7);
        }
        FlushInstructionCache(GetCurrentProcess(), at as *const _, 5);
    }
    loops::replaced(at, stub, what);
    Ok(())
}

// ---- The wait instructions replaced in the title's code (`LARP_PATCH_WAITS`) ----
//
// The title waits in a loop (RVA 0x4FB0AD0 of the retail image) with
// `monitorx` and `mwaitx`, which a processor without them faults on at
// every pass. Their emulation here is a no-op and a pause; at their first
// fault they are replaced by just that: `monitorx` by the 3-byte no-op
// `nop dword [rax]`, `mwaitx` by `pause` and a `nop`. The idea and the
// replacement bytes are DILIH's (DropItLikeItsHot, RicerBoy; larp-dilih
// 1.1, `LARP_PATCH_WAITS=1`), re-implemented here after dasidk's bandaid
// 1.0.7 (GPL-3.0-or-later), which carries it; ours is on by default and
// shares the one [`REPLACING`] flag. The three bytes change in one atomic
// exchange of the aligned word that holds them; a thread that had taken the
// old instruction faults, finds the replacement and goes on into it.

/// Waits replaced in the title's code.
#[cfg(windows)]
static WAITS_REPLACED: AtomicU64 = AtomicU64::new(0);

/// Whether `monitorx` and `mwaitx` are replaced in the title's code at their
/// first fault: `LARP_PATCH_WAITS`, on unless `0` or `off`.
#[cfg(windows)]
fn patches_waits() -> bool {
    static ON: AtomicU32 = AtomicU32::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let off = std::env::var("LARP_PATCH_WAITS").is_ok_and(|v| matches!(v.trim(), "0" | "off"));
            ON.store(if off { 1 } else { 2 }, Relaxed);
            !off
        }
    }
}

/// A wait instruction's three bytes (no prefix) and what replaces them.
fn wait_patch(op: Op) -> Option<([u8; 3], [u8; 3])> {
    match op {
        Op::Monitorx => Some(([0x0f, 0x01, 0xfa], [0x0f, 0x1f, 0x00])),
        Op::Mwaitx => Some(([0x0f, 0x01, 0xfb], [0xf3, 0x90, 0x90])),
        _ => None,
    }
}

/// Whether the bytes begin with what [`wait_patch`] writes.
fn is_wait_patch(bytes: &[u8]) -> bool {
    matches!(bytes, [0x0f, 0x1f, 0x00, ..] | [0xf3, 0x90, 0x90, ..])
}

/// Replaces the three bytes `old` at `at` by `new` in one atomic exchange of
/// the aligned word that holds them (8 bytes, or 16 where the processor
/// exchanges those). False where they cross such a word, another thread is
/// replacing, the page cannot be made writable, or the bytes changed.
///
/// # Safety
/// `at` is code of the process, and `new` does there what `old` does.
#[cfg(windows)]
unsafe fn patch_wait(at: u64, old: [u8; 3], new: [u8; 3]) -> bool {
    let narrow = (at & 7) + 3 <= 8;
    if !narrow && ((at & 15) + 3 > 16 || !std::is_x86_feature_detected!("cmpxchg16b")) {
        return false;
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let word = if narrow { at & !7 } else { at & !15 };
    let size = if narrow { 8 } else { 16 };
    let shift = 8 * (at - word) as u32;
    let wide = |b: [u8; 3]| (u128::from(b[0]) | u128::from(b[1]) << 8 | u128::from(b[2]) << 16) << shift;
    let mask = 0xff_ffffu128 << shift;
    let mut protection = 0;
    // SAFETY: an aligned word of code, made writable while it changes and
    // given its protection back; the exchange is atomic and fails if the
    // bytes are not `old` any more.
    let swapped = unsafe {
        if VirtualProtect(word as *const _, size, PAGE_EXECUTE_READWRITE, &mut protection) == 0 {
            false
        } else {
            let swapped = if narrow {
                let cell = AtomicU64::from_ptr(word as *mut u64);
                let was = cell.load(Relaxed);
                u128::from(was) & mask == wide(old)
                    && cell.compare_exchange(was, ((u128::from(was) & !mask) | wide(new)) as u64, Relaxed, Relaxed).is_ok()
            } else {
                let was = (word as *const u128).read_volatile();
                was & mask == wide(old) && swap16(word as *mut u128, was, (was & !mask) | wide(new))
            };
            VirtualProtect(word as *const _, size, protection, &mut protection);
            if swapped {
                FlushInstructionCache(GetCurrentProcess(), at as *const _, 3);
            }
            swapped
        }
    };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    if swapped {
        let n = WAITS_REPLACED.fetch_add(1, Relaxed) + 1;
        if n <= 8 {
            tracing::info!(
                at = format_args!("{at:#x}"),
                replaced = n,
                "console instructions: a {} replaced in the title's code (LARP_PATCH_WAITS)",
                if old[2] == 0xfa { "monitorx" } else { "mwaitx" }
            );
        }
    }
    swapped
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// A replacement retried while another test holds the one replacer's flag.
    fn until_free(f: impl Fn() -> Result<(), u64>) -> Result<(), u64> {
        loop {
            match f() {
                Err(BUSY) => std::thread::yield_now(),
                done => return done,
            }
        }
    }

    /// The four second-form loops of the retail memset, as the image has
    /// them: seven bytes before the `clzero`, eight from it.
    const LOOPS2: [([u8; 7], [u8; 8], usize, usize); 4] = [
        ([0x4c, 0x89, 0xd0, 0x49, 0x83, 0xc2, 0x40], [0x0f, 0x01, 0xfc, 0x4d, 0x39, 0xda, 0x72, 0xf1], 10, 11),
        ([0x4c, 0x89, 0xc8, 0x49, 0x83, 0xc1, 0x40], [0x0f, 0x01, 0xfc, 0x4d, 0x39, 0xd1, 0x72, 0xf1], 9, 10),
        ([0x4c, 0x89, 0xc0, 0x49, 0x83, 0xc0, 0x40], [0x0f, 0x01, 0xfc, 0x4d, 0x39, 0xc8, 0x72, 0xf1], 8, 9),
        ([0x48, 0x89, 0xd0, 0x48, 0x83, 0xc2, 0x40], [0x0f, 0x01, 0xfc, 0x4c, 0x39, 0xc2, 0x72, 0xf1], 2, 8),
    ];

    #[test]
    fn the_second_loop_form_is_recognised() {
        let at = 0x1_4000_0b53u64;
        for (before, after, counter, limit) in LOOPS2 {
            let l = loop2_form(&before, &after, at).expect("second form");
            assert_eq!((l.counter, l.limit, l.end), (counter, limit, at + 8));
            assert_eq!(l.cmp, [after[3], after[4], after[5]]);
        }
        let (before, after, ..) = LOOPS2[0];
        let mut far = after;
        far[7] = 0xf0; // jb not to the loop's head
        assert!(loop2_form(&before, &far, at).is_none());
        let mut step = before;
        step[6] = 0x20; // add r10, 20h
        assert!(loop2_form(&step, &after, at).is_none());
        // The first form is not the second.
        assert!(loop2_form(&[0x90; 7], &[0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48], at).is_none());
    }

    #[test]
    fn the_second_forms_stub_does_what_its_loop_does() {
        use iced_x86::Mnemonic;
        let (at, stub) = (0x1_4000_0b53u64, 0x1_4100_0000u64);
        let (before, after, ..) = LOOPS2[3]; // rdx and r8: S is rcx
        let l = loop2_form(&before, &after, at).unwrap();
        let code = stub_code2(at, stub, &l).expect("stub");
        let all: Vec<_> = Decoder::with_ip(64, &code, stub, DecoderOptions::NONE).into_iter().collect();
        let names: Vec<Mnemonic> = all.iter().map(|i| i.mnemonic()).collect();
        assert!(!names.contains(&Mnemonic::INVALID));
        assert_eq!(all[0].op0_register(), Register::RCX);
        let n = names.len();
        assert_eq!(
            names[n - 7..],
            [Mnemonic::Cmp, Mnemonic::Jae, Mnemonic::Mov, Mnemonic::Add, Mnemonic::Jmp, Mnemonic::Pop, Mnemonic::Jmp]
        );
        assert_eq!(all[n - 6].near_branch_target(), all[n - 2].ip()); // jae done
        assert_eq!(all[n - 3].near_branch_target(), all[1].ip()); // jmp again
        assert_eq!(all[n - 1].near_branch_target(), at + 8);
    }

    /// The second form in memory of ours, replaced and run from its head:
    /// the lines zeroed and the registers as the processor leaves them.
    #[test]
    fn a_second_form_loop_in_memory_is_replaced_and_runs() {
        let code = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as u64;
        assert_ne!(code, 0);
        let head = code + 0x40;
        let at = head + 7;
        let (before, after, ..) = LOOPS2[0]; // r10 counter, r11 limit
        unsafe {
            std::ptr::copy_nonoverlapping(before.as_ptr(), head as *mut u8, 7);
            std::ptr::copy_nonoverlapping(after.as_ptr(), at as *mut u8, 8);
            *((at + 8) as *mut u8) = 0xc3;
        }
        let l = unsafe { loop2_at(at) }.expect("second form in memory");
        assert_eq!(until_free(|| unsafe { patch_loop2(at, &l) }), Ok(()));
        assert_eq!(unsafe { *(at as *const u8) }, 0xe9);
        #[repr(align(64))]
        struct Buf([u8; 320]);
        let mut buf = Buf([0xaa; 320]);
        let start = buf.0.as_mut_ptr() as u64;
        let (rax, r10): (u64, u64);
        unsafe {
            std::arch::asm!(
                "call {f}",
                f = in(reg) head,
                out("rax") rax,
                inout("r10") start => r10,
                in("r11") start + 256,
                out("rcx") _,
            );
        }
        assert!(buf.0[..256].iter().all(|&b| b == 0));
        assert!(buf.0[256..].iter().all(|&b| b == 0xaa));
        assert_eq!((rax, r10), (start + 192, start + 256));
    }

    /// The whole second-form loop done in one exception: the same lines and
    /// registers, the thread after the loop.
    #[test]
    fn the_second_form_is_done_whole_in_software() {
        #[repr(align(64))]
        struct Buf([u8; 320]);
        let mut buf = Buf([0xaa; 320]);
        let start = buf.0.as_mut_ptr() as u64;
        let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
        ctx.Rax = start;
        ctx.R10 = start + 64;
        ctx.R11 = start + 256;
        ctx.Rip = 0x1000;
        assert!(unsafe { zero2(&mut ctx, 10, 11, 0x1008) });
        assert!(buf.0[..256].iter().all(|&b| b == 0));
        assert!(buf.0[256..].iter().all(|&b| b == 0xaa));
        assert_eq!((ctx.Rax, ctx.R10, ctx.Rip), (start + 192, start + 256, 0x1008));
        assert_eq!(ctx.EFlags & 0x41, 0x40); // ZF, not CF: rA == rB
    }

    /// `monitorx` and `mwaitx` replaced in memory of ours run natively.
    #[test]
    fn waits_are_replaced_and_run() {
        let code = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as u64;
        assert_ne!(code, 0);
        let bytes = [0x0f, 0x01, 0xfa, 0x0f, 0x01, 0xfb, 0xc3];
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), code as *mut u8, bytes.len()) };
        let (m, w) = (wait_patch(Op::Monitorx).unwrap(), wait_patch(Op::Mwaitx).unwrap());
        assert_eq!(until_free(|| if unsafe { patch_wait(code, m.0, m.1) } { Ok(()) } else { Err(BUSY) }), Ok(()));
        assert_eq!(until_free(|| if unsafe { patch_wait(code + 3, w.0, w.1) } { Ok(()) } else { Err(BUSY) }), Ok(()));
        let now = unsafe { std::slice::from_raw_parts(code as *const u8, 7) };
        assert_eq!(now, [0x0f, 0x1f, 0x00, 0xf3, 0x90, 0x90, 0xc3]);
        assert!(is_wait_patch(now) && is_wait_patch(&now[3..]));
        unsafe { std::arch::asm!("call {f}", f = in(reg) code) };
    }

    /// The one loop form is taken, and others are not.
    #[test]
    fn the_loop_form_is_recognised() {
        // clzero; add rax, 40h; cmp rax, rcx; jb -12
        let good = [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xc8, 0x72, 0xf4];
        assert_eq!(loop_form(&good), Some([0x48, 0x39, 0xc8]));
        // cmp rax, r8 (REX.B) is a register compare too.
        let mut r8 = good;
        r8[7..10].copy_from_slice(&[0x49, 0x3b, 0xc0]);
        assert!(loop_form(&r8).is_some());
        let mut far = good;
        far[11] = 0xf0;
        assert_eq!(loop_form(&far), None);
        let mut mem = good;
        mem[9] = 0x08; // cmp [rax], rcx: memory, not a register
        assert_eq!(loop_form(&mem), None);
        assert_eq!(loop_form(&good[..11]), None);
    }

    /// The stub is its 86 bytes: decoded, it is the push, the line's eight
    /// stores, the title's `cmp`, a `jb` back to its second instruction, the
    /// pop and a jump to the address after the loop.
    #[test]
    fn the_stub_does_what_the_loop_does() {
        use iced_x86::Mnemonic;
        let (at, stub) = (0x1_4000_1000u64, 0x1_4100_0000u64);
        let cmp = [0x48, 0x39, 0xc8]; // cmp rax, rcx: the limit is rcx, so S is rdx
        let code = stub_code(at, stub, cmp, 1).expect("stub");
        let all: Vec<_> = Decoder::with_ip(64, &code, stub, DecoderOptions::NONE).into_iter().collect();
        let names: Vec<Mnemonic> = all.iter().map(|i| i.mnemonic()).collect();
        assert_eq!(names.iter().filter(|&&m| m == Mnemonic::INVALID).count(), 0);
        assert_eq!(names[0], Mnemonic::Push);
        assert_eq!(all[0].op0_register(), Register::RDX);
        assert_eq!(names.iter().filter(|&&m| m == Mnemonic::Mov).count(), 9);
        assert_eq!(names[names.len() - 5..], [Mnemonic::Add, Mnemonic::Cmp, Mnemonic::Jb, Mnemonic::Pop, Mnemonic::Jmp]);
        assert_eq!(all[all.len() - 3].near_branch_target(), all[1].ip());
        assert_eq!(all[all.len() - 1].near_branch_target(), at + 12);
        // The stack pointer as the limit, or a stub out of reach: none.
        assert!(stub_code(at, stub, [0x48, 0x39, 0xe0], 4).is_none());
        assert!(stub_code(at, at + (1 << 32), cmp, 1).is_none());
        // The jump reaches the stub.
        let j = jump_to(at, stub).unwrap();
        let mut d = Decoder::with_ip(64, &j, at, DecoderOptions::NONE);
        assert_eq!(d.decode().near_branch_target(), stub);
    }

    /// A loop of the title's form in memory of ours is replaced: the five
    /// bytes become the jump, and the stub then zeroes as the loop would.
    #[test]
    fn a_loop_in_memory_is_replaced_and_its_stub_zeroes() {
        // The loop, then `ret`, in executable memory of the process.
        let code = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as u64;
        assert_ne!(code, 0);
        let at = code + 16;
        let lp = [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xc8, 0x72, 0xf4, 0xc3];
        unsafe { std::ptr::copy_nonoverlapping(lp.as_ptr(), at as *mut u8, lp.len()) };
        let r = until_free(|| unsafe { patch_loop(at, &lp, 1, at + 12) });
        assert_eq!(r, Ok(()));
        assert!(loops::is_replaced(at));
        let now = unsafe { std::slice::from_raw_parts(at as *const u8, 13) };
        assert_eq!(now[0], 0xe9);
        assert_eq!(now[5..], lp[5..]);
        // Run it: rax = buffer start, rcx = end; the stub zeroes 4 lines and returns.
        #[repr(align(64))]
        struct Buf([u8; 320]);
        let mut buf = Buf([0xaa; 320]);
        let start = buf.0.as_mut_ptr() as u64;
        unsafe {
            std::arch::asm!(
                "call {f}",
                f = in(reg) at,
                inout("rax") start => _,
                in("rcx") start + 256,
                out("rdx") _,
            );
        }
        assert!(buf.0[..256].iter().all(|&b| b == 0));
        assert!(buf.0[256..].iter().all(|&b| b == 0xaa));
    }

    #[test]
    fn decoded_cache_matches_signature_and_rejects_modified_bytes() {
        let mut cache = DecodedCache::EMPTY;
        let code = [0x0f, 0x01, 0xfc]; // clzero
        let decoded = classify(&code, 0x1000);
        assert_eq!(decoded.op, Some(Op::Clzero { addr32: false }));
        cache.insert(0x1000, &code, decoded);

        let (len, sig, hit) = cache.get(0x1000).expect("cached entry");
        assert_eq!(len, 3);
        assert_eq!(sig, &code);
        assert_eq!(hit, decoded);

        let patched = [0xeb, 0x01, 0xfc];
        assert_ne!(sig, &patched[..len]);
        assert!(cache.get(0x2000).is_none());
    }
}
