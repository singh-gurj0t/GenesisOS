//! With the `profile` feature: processor cycles spent in each stage of
//! decoding, for finding what to speed up. Without it, nothing.

#[derive(Clone, Copy, Debug)]
pub enum Stage {
    /// Partitions, modes and motion vectors.
    Modes,
    /// Coefficient tokens.
    Coefficients,
    Intra,
    Inter,
    Transform,
    LoopFilter,
}

pub const STAGES: [&str; 6] = ["modes", "coefficients", "intra", "inter", "transform", "loop filter"];

#[cfg(feature = "profile")]
static CYCLES: [core::sync::atomic::AtomicU64; 6] = [const { core::sync::atomic::AtomicU64::new(0) }; 6];

/// Times `f` as part of `stage`.
#[inline(always)]
pub(crate) fn time<T>(stage: Stage, f: impl FnOnce() -> T) -> T {
    #[cfg(feature = "profile")]
    {
        let start = unsafe { core::arch::x86_64::_rdtsc() };
        let r = f();
        let spent = unsafe { core::arch::x86_64::_rdtsc() } - start;
        CYCLES[stage as usize].fetch_add(spent, core::sync::atomic::Ordering::Relaxed);
        r
    }
    #[cfg(not(feature = "profile"))]
    {
        let _ = stage;
        f()
    }
}

/// Cycles per stage so far (all zero without the feature).
pub fn cycles() -> [u64; 6] {
    #[cfg(feature = "profile")]
    {
        core::array::from_fn(|i| CYCLES[i].load(core::sync::atomic::Ordering::Relaxed))
    }
    #[cfg(not(feature = "profile"))]
    {
        [0; 6]
    }
}
