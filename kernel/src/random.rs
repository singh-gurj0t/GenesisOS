//! Random numbers. `next` is quick, and good enough for things
//! like port numbers. `secure` is for keys and salts: a ChaCha20 generator
//! seeded once from the processor's hardware generator (RDRAND) where there
//! is one and from timing jitter, with fresh entropy stirred in each time.

use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use genesis_tls::rng::Rng;

use crate::sync::Mutex;
use crate::{interrupts, rtc};

static SECURE: Mutex<Option<Rng>> = Mutex::new(None);

static STATE: AtomicU64 = AtomicU64::new(0x853C_49E6_748F_EA9B);

fn timestamp() -> u64 {
    let (low, high): (u32, u32);
    unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack)) };
    (high as u64) << 32 | low as u64
}

fn has_rdrand() -> bool {
    let ecx: u32;
    unsafe {
        asm!("push rbx", "cpuid", "pop rbx", inout("eax") 1u32 => _, out("ecx") ecx, out("edx") _, options(nostack));
    }
    ecx & (1 << 30) != 0
}

/// The hardware generator's last output, to notice one that repeats.
static LAST_RDRAND: AtomicU64 = AtomicU64::new(0);

fn rdrand() -> Option<u64> {
    for _ in 0..10 {
        let (value, ok): (u64, u8);
        unsafe { asm!("rdrand {v}", "setc {ok}", v = out(reg) value, ok = out(reg_byte) ok, options(nomem, nostack)) };
        // Some processors' firmware leaves RDRAND broken, always giving
        // all ones (or the same number): that's no randomness at all.
        if ok == 1 && value != 0 && value != u64::MAX && LAST_RDRAND.swap(value, Relaxed) != value {
            return Some(value);
        }
    }
    None
}

/// The next random 64 bits.
pub fn next() -> u64 {
    let time = rtc::now();
    let clock = (time.second as u64) | (time.minute as u64) << 8 | (time.hour as u64) << 16 | (time.day as u64) << 24;
    let hardware = if has_rdrand() { rdrand().unwrap_or(0) } else { 0 };
    let mixed = timestamp() ^ interrupts::ticks().rotate_left(32) ^ clock.rotate_left(17) ^ hardware;
    // SplitMix64 on a running state, so calls in quick succession differ.
    let mut z = STATE.fetch_add(0x9E37_79B9_7F4A_7C15 ^ mixed, Relaxed).wrapping_add(mixed);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Entropy to seed the secure generator with: the hardware generator's
/// output if there is one, and the jitter in how long small pieces of work
/// take (caches, interrupts and the hypervisor all disturb it), read off
/// the time stamp counter.
fn entropy() -> Vec<u8> {
    let mut pool = Vec::with_capacity(4096);
    if has_rdrand() {
        for _ in 0..16 {
            if let Some(value) = rdrand() {
                pool.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    let mut previous = timestamp();
    for i in 0..2048u64 {
        let mut work = previous;
        for _ in 0..(i % 13 + 1) * 8 {
            work = work.rotate_left(7) ^ timestamp();
        }
        let now = timestamp();
        pool.extend_from_slice(&((now - previous) as u16 ^ work as u16).to_le_bytes());
        previous = now;
    }
    pool.extend_from_slice(&interrupts::ticks().to_le_bytes());
    pool.extend_from_slice(&next().to_le_bytes());
    pool
}

/// 64 unpredictable bits, for numbers someone forging packets mustn't be
/// able to guess: DNS and DHCP identifiers, TCP sequence numbers, ports.
pub fn secure_u64() -> u64 {
    let mut bytes = [0u8; 8];
    secure(&mut bytes);
    u64::from_le_bytes(bytes)
}

/// Random bytes for keys and salts.
pub fn secure(out: &mut [u8]) {
    let mut generator = SECURE.lock();
    let rng = generator.get_or_insert_with(|| Rng::new(&entropy()));
    let mut fresh = timestamp().to_le_bytes().to_vec();
    if has_rdrand() && let Some(value) = rdrand() {
        fresh.extend_from_slice(&value.to_le_bytes());
    }
    rng.stir(&fresh);
    rng.fill(out);
}

