//! With the `profile` feature: processor cycles spent in each stage of
//! decoding, for finding what to speed up. Without it, nothing.

#[derive(Clone, Copy, Debug)]
pub enum Stage {
    /// All tile decoding (includes the four stages after it).
    Tiles,
    Coefficients,
    Intra,
    Inter,
    /// Dequantisation and inverse transforms.
    Reconstruct,
    LoopFilter,
    Cdef,
    /// Super-resolution and loop restoration.
    Restoration,
    /// Motion field storage, reference update, output and film grain.
    Wrapup,
    /// Setting up a frame: its state and buffers, motion field estimation.
    Setup,
}

pub const STAGES: [&str; 10] =
    ["tiles", "coefficients", "intra", "inter", "reconstruct", "loop filter", "cdef", "restoration", "wrapup", "setup"];

#[cfg(feature = "profile")]
static CYCLES: [core::sync::atomic::AtomicU64; 10] = [const { core::sync::atomic::AtomicU64::new(0) }; 10];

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
pub fn cycles() -> [u64; 10] {
    #[cfg(feature = "profile")]
    {
        core::array::from_fn(|i| CYCLES[i].load(core::sync::atomic::Ordering::Relaxed))
    }
    #[cfg(not(feature = "profile"))]
    {
        [0; 10]
    }
}
