//! The decoders' threads: the program's shared pool (`genesis::thread::
//! pool`), one thread a core. VP9 decodes tile columns and loop-filter rows
//! on it in parallel, and AV1 tiles, deblocking bands, CDEF rows and
//! restoration stripes.

use alloc::sync::Arc;

use genesis::thread;
use genesis_video::vp9::{self, Pool};

/// A VP9 decoder that uses the pool.
pub fn decoder() -> vp9::Decoder {
    let mut decoder = vp9::Decoder::new();
    decoder.set_pool(Arc::new(Shared));
    decoder
}

/// An AV1 decoder that uses the same pool.
pub fn av1_decoder() -> genesis_av1::Decoder {
    let mut decoder = genesis_av1::Decoder::new();
    decoder.set_pool(Arc::new(Shared));
    decoder
}

/// The program's shared pool, as the decoders ask for one.
struct Shared;

impl Pool for Shared {
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        thread::parallel(count, job);
    }

    fn relax(&self) {
        // Let another thread run: there may be more threads than cores.
        thread::yield_now();
    }
}

impl genesis_av1::Pool for Shared {
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        thread::parallel(count, job);
    }
}
