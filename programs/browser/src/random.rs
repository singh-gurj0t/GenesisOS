//! Random bytes, for WebSockets' keys and masks: from the processor's own
//! generator (RDRAND) where it has one, else stirred from its cycle
//! counter.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

static STATE: AtomicU64 = AtomicU64::new(0);

fn has_rdrand() -> bool {
    // CPUID leaf 1: ECX bit 30.
    let ecx: u32;
    unsafe {
        core::arch::asm!(
            "mov {tmp:r}, rbx",
            "cpuid",
            "mov rbx, {tmp:r}",
            tmp = out(reg) _,
            inout("eax") 1u32 => _,
            out("ecx") ecx,
            out("edx") _,
        );
    }
    ecx & (1 << 30) != 0
}

fn rdrand() -> Option<u64> {
    for _ in 0..10 {
        let value: u64;
        let ok: u8;
        unsafe {
            core::arch::asm!("rdrand {v}", "setc {ok}", v = out(reg) value, ok = out(reg_byte) ok);
        }
        if ok != 0 {
            return Some(value);
        }
    }
    None
}

/// 64 random bits.
pub fn next() -> u64 {
    if has_rdrand()
        && let Some(value) = rdrand()
    {
        return value;
    }
    // xorshift, seeded from the cycle counter and stirred with it.
    let mut x = STATE.load(Relaxed) ^ genesis::cycles().rotate_left(17) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    STATE.store(x, Relaxed);
    x
}

pub fn bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    for chunk in out.chunks_mut(8) {
        let value = next().to_le_bytes();
        chunk.copy_from_slice(&value[..chunk.len()]);
    }
    out
}
