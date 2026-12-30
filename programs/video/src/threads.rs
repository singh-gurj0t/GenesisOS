//! The decoders' thread pool, on Genesis's threads: VP9 decodes tile
//! columns and loop-filter rows in parallel when it's given one, and AV1
//! tiles, deblocking bands, CDEF rows and restoration stripes. One set of
//! threads serves both.

use alloc::sync::Arc;

use genesis::sync::{Condvar, Mutex};
use genesis::thread;
use genesis_video::vp9::{self, Pool};

/// A VP9 decoder that uses the pool (started the first time it's asked
/// for).
pub fn decoder() -> vp9::Decoder {
    let mut decoder = vp9::Decoder::new();
    decoder.set_pool(pool());
    decoder
}

/// An AV1 decoder that uses the same pool.
pub fn av1_decoder() -> genesis_av1::Decoder {
    let mut decoder = genesis_av1::Decoder::new();
    decoder.set_pool(pool());
    decoder
}

/// How many threads decode: the processor's cores, up to 8.
fn threads() -> usize {
    thread::cores().clamp(1, 8)
}

static POOL: Mutex<Option<Arc<GenesisPool>>> = Mutex::new(None);

fn pool() -> Arc<GenesisPool> {
    POOL.lock().get_or_insert_with(|| Arc::new(GenesisPool::new(threads()))).clone()
}

/// The job being run, its lifetime erased: `run` doesn't return until
/// every call of it has.
#[derive(Clone, Copy)]
struct Job(*const (dyn Fn(usize) + Sync + 'static));

// SAFETY: the job is `Sync`, and outlives every use (see `Job`).
unsafe impl Send for Job {}

struct State {
    job: Option<Job>,
    count: usize,
    next: usize,
    running: usize,
}

struct Inner {
    state: Mutex<State>,
    work: Condvar,
    done: Condvar,
}

/// Persistent worker threads; whoever calls `run` works too.
pub struct GenesisPool {
    inner: Arc<Inner>,
}

impl GenesisPool {
    fn new(threads: usize) -> GenesisPool {
        let inner = Arc::new(Inner {
            state: Mutex::new(State { job: None, count: 0, next: 0, running: 0 }),
            work: Condvar::new(),
            done: Condvar::new(),
        });
        for _ in 1..threads {
            let inner = inner.clone();
            // The workers live as long as the program.
            let started = thread::Builder::new().stack_size(512 * 1024).spawn(move || worker(&inner));
            if started.is_err() {
                break;
            }
        }
        GenesisPool { inner }
    }
}

fn worker(inner: &Inner) {
    let mut state = inner.state.lock();
    loop {
        match state.job {
            Some(job) if state.next < state.count => {
                let i = state.next;
                state.next += 1;
                state.running += 1;
                drop(state);
                // SAFETY: see `Job`.
                unsafe { (*job.0)(i) };
                state = inner.state.lock();
                state.running -= 1;
                if state.next >= state.count && state.running == 0 {
                    inner.done.notify_all();
                }
            }
            _ => state = inner.work.wait(state),
        }
    }
}

impl Pool for GenesisPool {
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        // SAFETY: this doesn't return until every call has (see `Job`).
        let erased: &'static (dyn Fn(usize) + Sync) = unsafe { core::mem::transmute(job) };
        let mut state = self.inner.state.lock();
        state.job = Some(Job(erased));
        state.count = count;
        state.next = 0;
        state.running = 0;
        self.inner.work.notify_all();
        while state.next < state.count {
            let i = state.next;
            state.next += 1;
            state.running += 1;
            drop(state);
            job(i);
            state = self.inner.state.lock();
            state.running -= 1;
        }
        while state.running > 0 {
            state = self.inner.done.wait(state);
        }
        state.job = None;
    }

    fn relax(&self) {
        // Let another thread run: there may be more threads than cores.
        thread::yield_now();
    }
}

impl genesis_av1::Pool for GenesisPool {
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        Pool::run(self, count, job);
    }
}
