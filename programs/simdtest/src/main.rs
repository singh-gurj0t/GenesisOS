//! Checks that programs can use SIMD on several threads at once: that each
//! thread's vector registers (all 16 YMM registers, MXCSR and the x87
//! control word) survive being switched away from, by preemption, by a
//! system call and by sleeping; that AVX2 code gives the same answers on
//! many threads as plain code; and that threads, joining, detaching,
//! futexes, `Mutex` and `Condvar` work.
//!
//! `simdtest [threads] [rounds]` (8 and 300 if not given) prints what it
//! checked and ends with `simdtest: PASS` or `simdtest: FAIL`. Without
//! AVX2 (QEMU's plain processor) it checks the XMM registers instead.
//! `simdtest crash` crashes one of several threads on purpose, which
//! should end the whole program (the shell then says it exited with -9).
//!
//! The vector code is in assembly, in naked functions. Programs are built
//! for `x86_64-unknown-none`, a soft-float target on which the compiler has
//! no vector registers at all: `core::arch` intrinsics there compile into
//! plain scalar code (even in `#[target_feature(enable = "avx2")]`
//! functions), and `asm!` can't name vector registers. A function called
//! through the System V convention may change every vector register (they
//! are all caller-saved), so assembly functions are free to use them.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::arch::naked_asm;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

use genesis::sync::{Condvar, Mutex, Wait, futex_wait, futex_wake};
use genesis::{cpu, println, thread};

genesis::entry!(main);

/// How many `u32`s of data each thread's AVX2 work mixes, per pass.
const DATA_WORDS: usize = 4096;

fn main() {
    if genesis::args().trim() == "crash" {
        crash();
    }
    let mut words = genesis::args().split_whitespace();
    let threads: usize = words.next().and_then(|w| w.parse().ok()).unwrap_or(8).clamp(1, 32);
    let rounds: u32 = words.next().and_then(|w| w.parse().ok()).unwrap_or(300).max(3);
    let avx2 = cpu::has_avx2();
    println!(
        "simdtest: {threads} threads, {rounds} rounds each, on {} cores; SSE4.1 {}, AVX {}, AVX2 {}",
        thread::cores(),
        yes(cpu::has_sse41()),
        yes(cpu::has_avx()),
        yes(avx2)
    );
    let start = genesis::uptime_ms();
    let mut problems = Vec::new();
    registers(threads, rounds, avx2, &mut problems);
    if avx2 {
        avx2_work(threads, rounds, &mut problems);
    } else {
        println!("simdtest: no AVX2 here, so no AVX2 work (run QEMU with -CpuFeatures '+avx,+avx2,+xsave')");
    }
    locks(threads, &mut problems);
    futexes(&mut problems);
    let seconds = (genesis::uptime_ms() - start) as f64 / 1000.0;
    if problems.is_empty() {
        println!("simdtest: PASS ({seconds:.1} s)");
    } else {
        for problem in problems.iter().take(20) {
            println!("simdtest: {problem}");
        }
        println!("simdtest: FAIL: {} problems", problems.len());
        genesis::exit(1);
    }
}

fn yes(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

/// Something to put in the registers: different for every thread, round
/// and register.
fn pattern(seed: u64, index: usize) -> u32 {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (index as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 31;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    (x ^ x >> 29) as u32
}

/// What a round trip puts in and gets back: 16 registers of 8 words (YMM;
/// XMM uses the first 4 of each), then MXCSR and the x87 control word to
/// set, and the defaults to put back after.
#[repr(C, align(32))]
struct Registers {
    words: [u32; 128],
    mxcsr: u32,
    fcw: u32,
    default_mxcsr: u32,
    default_fcw: u32,
}

impl Registers {
    fn new(seed: u64) -> Registers {
        let rounding = (seed % 4) as u32;
        Registers {
            words: core::array::from_fn(|i| pattern(seed, i)),
            // Exceptions masked, the rounding mode, and flush-to-zero for
            // some.
            mxcsr: 0x1F80 | (rounding << 13) | (((seed / 4) % 2) as u32 * 0x8000),
            // Exceptions masked, precision and rounding chosen.
            fcw: 0x007F | (((seed / 2) % 4) as u32 * 0x100) | (rounding << 10),
            default_mxcsr: 0x1F80,
            default_fcw: 0x037F,
        }
    }
}

/// How a round trip leaves its registers: spinning (so the timer can
/// switch threads), in a system call that switches (yield), or asleep.
#[derive(Clone, Copy)]
enum Away {
    Spin = 0,
    Yield = 1,
    Sleep = 2,
}

/// Loads every YMM register, MXCSR and the x87 control word from `input`,
/// goes `away` (spinning `spins` times, yielding, or sleeping for 1 ms),
/// and stores them all into `out`; then puts MXCSR and the control word
/// back to their defaults. (System V: input in RDI, out in RSI, away in
/// RDX, spins in RCX. The system calls change RCX, R11 and the argument
/// registers, so they're kept in R12-R15, which are saved.)
#[unsafe(naked)]
unsafe extern "sysv64" fn ymm_round_trip(input: *const Registers, out: *mut Registers, away: u64, spins: u64) {
    naked_asm!(
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov r12, rdi",
        "mov r13, rsi",
        "mov r14, rdx",
        "mov r15, rcx",
        "ldmxcsr [r12 + 512]",
        "fldcw [r12 + 516]",
        "vmovdqa ymm0, [r12]",
        "vmovdqa ymm1, [r12 + 32]",
        "vmovdqa ymm2, [r12 + 64]",
        "vmovdqa ymm3, [r12 + 96]",
        "vmovdqa ymm4, [r12 + 128]",
        "vmovdqa ymm5, [r12 + 160]",
        "vmovdqa ymm6, [r12 + 192]",
        "vmovdqa ymm7, [r12 + 224]",
        "vmovdqa ymm8, [r12 + 256]",
        "vmovdqa ymm9, [r12 + 288]",
        "vmovdqa ymm10, [r12 + 320]",
        "vmovdqa ymm11, [r12 + 352]",
        "vmovdqa ymm12, [r12 + 384]",
        "vmovdqa ymm13, [r12 + 416]",
        "vmovdqa ymm14, [r12 + 448]",
        "vmovdqa ymm15, [r12 + 480]",
        "cmp r14, 1",
        "je 3f",
        "cmp r14, 2",
        "je 4f",
        "2:",
        "dec r15",
        "jnz 2b",
        "jmp 5f",
        "3:",
        "mov eax, 5", // YIELD
        "syscall",
        "jmp 5f",
        "4:",
        "mov eax, 3", // SLEEP, 1 ms
        "mov edi, 1",
        "syscall",
        "5:",
        "vmovdqa [r13], ymm0",
        "vmovdqa [r13 + 32], ymm1",
        "vmovdqa [r13 + 64], ymm2",
        "vmovdqa [r13 + 96], ymm3",
        "vmovdqa [r13 + 128], ymm4",
        "vmovdqa [r13 + 160], ymm5",
        "vmovdqa [r13 + 192], ymm6",
        "vmovdqa [r13 + 224], ymm7",
        "vmovdqa [r13 + 256], ymm8",
        "vmovdqa [r13 + 288], ymm9",
        "vmovdqa [r13 + 320], ymm10",
        "vmovdqa [r13 + 352], ymm11",
        "vmovdqa [r13 + 384], ymm12",
        "vmovdqa [r13 + 416], ymm13",
        "vmovdqa [r13 + 448], ymm14",
        "vmovdqa [r13 + 480], ymm15",
        "stmxcsr [r13 + 512]",
        "fnstcw [r13 + 516]",
        "ldmxcsr [r12 + 520]",
        "fldcw [r12 + 524]",
        "vzeroupper",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "ret",
    )
}

/// The same with the XMM registers, for processors without AVX.
#[unsafe(naked)]
unsafe extern "sysv64" fn xmm_round_trip(input: *const Registers, out: *mut Registers, away: u64, spins: u64) {
    naked_asm!(
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov r12, rdi",
        "mov r13, rsi",
        "mov r14, rdx",
        "mov r15, rcx",
        "ldmxcsr [r12 + 512]",
        "fldcw [r12 + 516]",
        "movdqa xmm0, [r12]",
        "movdqa xmm1, [r12 + 32]",
        "movdqa xmm2, [r12 + 64]",
        "movdqa xmm3, [r12 + 96]",
        "movdqa xmm4, [r12 + 128]",
        "movdqa xmm5, [r12 + 160]",
        "movdqa xmm6, [r12 + 192]",
        "movdqa xmm7, [r12 + 224]",
        "movdqa xmm8, [r12 + 256]",
        "movdqa xmm9, [r12 + 288]",
        "movdqa xmm10, [r12 + 320]",
        "movdqa xmm11, [r12 + 352]",
        "movdqa xmm12, [r12 + 384]",
        "movdqa xmm13, [r12 + 416]",
        "movdqa xmm14, [r12 + 448]",
        "movdqa xmm15, [r12 + 480]",
        "cmp r14, 1",
        "je 3f",
        "cmp r14, 2",
        "je 4f",
        "2:",
        "dec r15",
        "jnz 2b",
        "jmp 5f",
        "3:",
        "mov eax, 5",
        "syscall",
        "jmp 5f",
        "4:",
        "mov eax, 3",
        "mov edi, 1",
        "syscall",
        "5:",
        "movdqa [r13], xmm0",
        "movdqa [r13 + 32], xmm1",
        "movdqa [r13 + 64], xmm2",
        "movdqa [r13 + 96], xmm3",
        "movdqa [r13 + 128], xmm4",
        "movdqa [r13 + 160], xmm5",
        "movdqa [r13 + 192], xmm6",
        "movdqa [r13 + 224], xmm7",
        "movdqa [r13 + 256], xmm8",
        "movdqa [r13 + 288], xmm9",
        "movdqa [r13 + 320], xmm10",
        "movdqa [r13 + 352], xmm11",
        "movdqa [r13 + 384], xmm12",
        "movdqa [r13 + 416], xmm13",
        "movdqa [r13 + 448], xmm14",
        "movdqa [r13 + 480], xmm15",
        "stmxcsr [r13 + 512]",
        "fnstcw [r13 + 516]",
        "ldmxcsr [r12 + 520]",
        "fldcw [r12 + 524]",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "ret",
    )
}

/// What one thread's round trips found wrong, and how many it did.
struct RoundTrips {
    problems: Vec<String>,
    spins: u32,
    yields: u32,
    sleeps: u32,
}

/// Every thread fills its registers with its own values, goes away, and
/// checks they come back unchanged, `rounds` times.
fn registers(threads: usize, rounds: u32, ymm: bool, problems: &mut Vec<String>) {
    let lanes = if ymm { 8 } else { 4 };
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            thread::spawn(move || {
                let mut found = RoundTrips { problems: Vec::new(), spins: 0, yields: 0, sleeps: 0 };
                let mut out = Registers::new(0);
                for round in 0..rounds {
                    let seed = (t as u64 + 1) << 32 | round as u64;
                    let input = Registers::new(seed);
                    let away = match round % 3 {
                        0 => Away::Spin,
                        1 => Away::Yield,
                        _ => Away::Sleep,
                    };
                    match away {
                        Away::Spin => found.spins += 1,
                        Away::Yield => found.yields += 1,
                        Away::Sleep => found.sleeps += 1,
                    }
                    // About 2-5 ms of spinning: across a whole run, the
                    // timer switches threads in the middle of many.
                    let spins = 3_000_000 + (seed % 7) * 1_000_000;
                    if ymm {
                        // SAFETY: the processor has AVX (checked in `main`),
                        // and both are `Registers`.
                        unsafe { ymm_round_trip(&input, &mut out, away as u64, spins) };
                    } else {
                        // SAFETY: every 64-bit processor has SSE2.
                        unsafe { xmm_round_trip(&input, &mut out, away as u64, spins) };
                    }
                    for register in 0..16 {
                        let range = register * 8..register * 8 + lanes;
                        if input.words[range.clone()] != out.words[range] {
                            found.problems.push(format!("thread {t} round {round}: {}mm{register} changed", if ymm { 'y' } else { 'x' }));
                        }
                    }
                    if out.mxcsr & 0xFFC0 != input.mxcsr {
                        found.problems.push(format!("thread {t} round {round}: MXCSR {:#x} came back as {:#x}", input.mxcsr, out.mxcsr));
                    }
                    if out.fcw & 0x0F3F != input.fcw & 0x0F3F {
                        found.problems.push(format!("thread {t} round {round}: x87 control word {:#x} came back as {:#x}", input.fcw, out.fcw));
                    }
                }
                found
            })
        })
        .collect();
    let (mut spins, mut yields, mut sleeps, mut bad) = (0, 0, 0, 0);
    for handle in handles {
        let found = handle.join();
        spins += found.spins;
        yields += found.yields;
        sleeps += found.sleeps;
        bad += found.problems.len();
        problems.extend(found.problems);
    }
    let kind = if ymm { "YMM" } else { "XMM" };
    println!(
        "simdtest: {kind} registers, MXCSR and x87 control word on {threads} threads: {} round trips ({spins} spinning, {yields} yielding, {sleeps} sleeping), {}",
        spins + yields + sleeps,
        if bad == 0 { String::from("all came back intact") } else { format!("{bad} problems") }
    );
}

/// The words a thread's AVX2 work mixes.
fn data(seed: u64) -> Vec<u32> {
    (0..DATA_WORDS).map(|i| pattern(seed, i)).collect()
}

/// Mixes data into eight lanes with AVX2, in registers: for each group of
/// eight words, `a = (a ^ words) * 0x01000193`, `b += a >> 7`, and `b`'s
/// lanes turn within each half; at the end, `a ^ b`. `state` holds `a`
/// then `b` to start with, and gets the result in its first eight words.
/// (System V: data in RDI, groups of eight in RSI (at least 1), passes over
/// them all in RDX (at least 1), state in RCX.)
#[unsafe(naked)]
unsafe extern "sysv64" fn mix_avx2_asm(data: *const u32, groups: u64, passes: u64, state: *mut u32) {
    naked_asm!(
        "vmovdqu ymm0, [rcx]",
        "vmovdqu ymm1, [rcx + 32]",
        "mov eax, 0x01000193",
        "vmovd xmm2, eax",
        "vpbroadcastd ymm2, xmm2",
        "2:",
        "mov r8, rdi",
        "mov r9, rsi",
        "3:",
        "vpxor ymm0, ymm0, [r8]",
        "vpmulld ymm0, ymm0, ymm2",
        "vpsrld ymm3, ymm0, 7",
        "vpaddd ymm1, ymm1, ymm3",
        // In each half: lane 0 takes lane 3's, 1 lane 0's, 2 lane 1's,
        // 3 lane 2's.
        "vpshufd ymm1, ymm1, 0x93",
        "add r8, 32",
        "dec r9",
        "jnz 3b",
        "dec rdx",
        "jnz 2b",
        "vpxor ymm0, ymm0, ymm1",
        "vmovdqu [rcx], ymm0",
        "vzeroupper",
        "ret",
    )
}

/// `mix_avx2_asm` over `data`, `passes` times.
fn mix_avx2(data: &[u32], passes: u32) -> [u32; 8] {
    let mut state: [u32; 16] = core::array::from_fn(|i| 0x9E37_79B9u32.wrapping_mul(i as u32 + 1));
    let groups = (data.len() / 8) as u64;
    assert!(groups > 0 && passes > 0);
    // SAFETY: the processor has AVX2 (checked in `main`); `data` holds
    // `groups` groups of eight, and `state` sixteen words.
    unsafe { mix_avx2_asm(data.as_ptr(), groups, passes as u64, state.as_mut_ptr()) };
    core::array::from_fn(|i| state[i])
}

/// The same, a word at a time.
fn mix_plain(data: &[u32], passes: u32) -> [u32; 8] {
    let mut a: [u32; 8] = core::array::from_fn(|i| 0x9E37_79B9u32.wrapping_mul(i as u32 + 1));
    let mut b: [u32; 8] = core::array::from_fn(|i| 0x9E37_79B9u32.wrapping_mul(i as u32 + 9));
    for _ in 0..passes {
        for chunk in data.as_chunks::<8>().0 {
            for lane in 0..8 {
                a[lane] = (a[lane] ^ chunk[lane]).wrapping_mul(0x0100_0193);
                b[lane] = b[lane].wrapping_add(a[lane] >> 7);
            }
            for half in [0, 4] {
                let old = [b[half], b[half + 1], b[half + 2], b[half + 3]];
                b[half] = old[3];
                b[half + 1] = old[0];
                b[half + 2] = old[1];
                b[half + 3] = old[2];
            }
        }
    }
    core::array::from_fn(|lane| a[lane] ^ b[lane])
}

/// Every thread mixes its own data with AVX2, long enough (over 100 ms,
/// 8 threads to 4 cores) to be switched away from in the middle several
/// times; then the same with plain code (which uses no vector registers)
/// to check the answer.
fn avx2_work(threads: usize, rounds: u32, problems: &mut Vec<String>) {
    let passes = rounds * 256;
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            thread::Builder::new()
                .stack_size(64 * 1024)
                .spawn(move || {
                    let data = data(t as u64 + 100);
                    let started = genesis::uptime_ms();
                    let vector = mix_avx2(&data, passes);
                    let took = genesis::uptime_ms() - started;
                    (vector, mix_plain(&data, passes), took)
                })
                .expect("couldn't start a thread")
        })
        .collect();
    let mut wrong = 0;
    let mut longest = 0;
    for (t, handle) in handles.into_iter().enumerate() {
        let (vector, plain, took) = handle.join();
        longest = longest.max(took);
        if vector != plain {
            wrong += 1;
            problems.push(format!("thread {t}: AVX2 mixing gave {vector:08x?}, plain code {plain:08x?}"));
        }
    }
    let words = threads as u64 * DATA_WORDS as u64 * passes as u64;
    println!(
        "simdtest: AVX2 work on {threads} threads ({} million words, the longest thread {longest} ms): {}",
        words / 1_000_000,
        if wrong == 0 { String::from("every answer matches plain code") } else { format!("{wrong} wrong") }
    );
}

/// Threads take turns with a `Mutex`, start together at a `Condvar`'s
/// signal, and one runs detached.
fn locks(threads: usize, problems: &mut Vec<String>) {
    const EACH: u64 = 20_000;
    struct Shared {
        gate: Mutex<bool>,
        opened: Condvar,
        counter: Mutex<u64>,
        waiting: AtomicU64,
    }
    let shared = Arc::new(Shared { gate: Mutex::new(false), opened: Condvar::new(), counter: Mutex::new(0), waiting: AtomicU64::new(0) });
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let shared = shared.clone();
            thread::spawn(move || {
                shared.waiting.fetch_add(1, SeqCst);
                drop(shared.opened.wait_while(shared.gate.lock(), |open| !*open));
                for i in 0..EACH {
                    *shared.counter.lock() += 1;
                    if i % 4096 == 0 {
                        thread::yield_now();
                    }
                }
                t as i64 * 3
            })
        })
        .collect();
    // Open the gate once every thread is waiting at it (or nearly).
    while shared.waiting.load(SeqCst) < threads as u64 {
        thread::sleep(1);
    }
    *shared.gate.lock() = true;
    shared.opened.notify_all();
    let mut returned = true;
    for (t, handle) in handles.into_iter().enumerate() {
        returned &= handle.join() == t as i64 * 3;
    }
    let total = *shared.counter.lock();
    if total != threads as u64 * EACH {
        problems.push(format!("the shared counter reached {total}, not {}", threads as u64 * EACH));
    }
    if !returned {
        problems.push(String::from("a joined thread's result was wrong"));
    }

    // A detached thread: nobody joins it; it says it's done through a
    // futex.
    let done = Arc::new(AtomicU32::new(0));
    let flag = done.clone();
    drop(thread::spawn(move || {
        thread::sleep(5);
        flag.store(1, SeqCst);
        futex_wake(&flag, 1);
    }));
    let started = genesis::uptime_ms();
    while done.load(SeqCst) == 0 && genesis::uptime_ms() - started < 5000 {
        futex_wait(&done, 0, Some(1000));
    }
    if done.load(SeqCst) != 1 {
        problems.push(String::from("a detached thread never finished"));
    }
    println!(
        "simdtest: Mutex counter {total} of {} from {threads} threads started by a Condvar; joins {}; detached thread {}",
        threads as u64 * EACH,
        if returned { "right" } else { "WRONG" },
        if done.load(SeqCst) == 1 { "finished" } else { "LOST" }
    );
}

/// Futex waits that time out, and that don't wait at all.
fn futexes(problems: &mut Vec<String>) {
    let word = AtomicU32::new(7);
    let changed = futex_wait(&word, 8, Some(1000));
    let started = genesis::uptime_ms();
    let timed_out = futex_wait(&word, 7, Some(30));
    let waited = genesis::uptime_ms() - started;
    if changed != Wait::Changed {
        problems.push(format!("a futex wait for a value the word didn't hold gave {changed:?}"));
    }
    if timed_out != Wait::TimedOut || waited < 25 {
        problems.push(format!("a 30 ms futex wait gave {timed_out:?} after {waited} ms"));
    }
    println!("simdtest: futex wait for the wrong value: {changed:?}; 30 ms timeout: {timed_out:?} after {waited} ms");
}

/// Starts threads that wait and work, and one that crashes: Genesis should
/// end the whole program, this thread (waiting to join) included.
fn crash() -> ! {
    let handles: Vec<_> = (0..4)
        .map(|t| {
            thread::spawn(move || {
                let word = AtomicU32::new(0);
                // Two wait forever on a futex, two keep sleeping. (Nothing
                // changes the word.)
                while word.load(SeqCst) == 0 {
                    if t % 2 == 0 {
                        futex_wait(&word, 0, None);
                    } else {
                        thread::sleep(10);
                    }
                }
            })
        })
        .collect();
    let crasher = thread::spawn(|| {
        thread::sleep(50);
        println!("simdtest: a thread crashes now, on purpose");
        // SAFETY: none: this is the crash.
        unsafe { core::ptr::write_volatile(core::ptr::without_provenance_mut::<u64>(8), 1) };
    });
    crasher.join();
    for handle in handles {
        handle.join();
    }
    println!("simdtest: FAIL: still running after a thread crashed");
    genesis::exit(1)
}
