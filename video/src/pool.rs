//! A `vp9::Pool` of persistent `std` threads, for the build machine's tests
//! and benchmarks (Genesis's Video app has its own on `genesis::thread`).
//! With the `std` feature.

extern crate std;

use crate::vp9::Pool;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::vec::Vec;

/// The job being run, with its lifetime erased: `run` doesn't return until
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
    quit: bool,
}

struct Inner {
    state: Mutex<State>,
    work: Condvar,
    done: Condvar,
}

pub struct StdPool {
    inner: Arc<Inner>,
    workers: Vec<JoinHandle<()>>,
}

impl StdPool {
    /// A pool of `threads` threads in all (the caller of `run` is one).
    pub fn new(threads: usize) -> StdPool {
        let inner = Arc::new(Inner {
            state: Mutex::new(State { job: None, count: 0, next: 0, running: 0, quit: false }),
            work: Condvar::new(),
            done: Condvar::new(),
        });
        let workers = (1..threads.max(1))
            .map(|_| {
                let inner = inner.clone();
                std::thread::spawn(move || {
                    let mut state = inner.state.lock().unwrap();
                    loop {
                        if state.quit {
                            return;
                        }
                        match state.job {
                            Some(job) if state.next < state.count => {
                                let i = state.next;
                                state.next += 1;
                                state.running += 1;
                                drop(state);
                                // SAFETY: see `Job`.
                                unsafe { (*job.0)(i) };
                                state = inner.state.lock().unwrap();
                                state.running -= 1;
                                if state.next >= state.count && state.running == 0 {
                                    inner.done.notify_all();
                                }
                            }
                            _ => state = inner.work.wait(state).unwrap(),
                        }
                    }
                })
            })
            .collect();
        StdPool { inner, workers }
    }
}

impl Pool for StdPool {
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        // SAFETY: this function doesn't return until every call has (see
        // `Job`), so erasing the lifetime is fine.
        let erased: &'static (dyn Fn(usize) + Sync) = unsafe { core::mem::transmute(job) };
        let mut state = self.inner.state.lock().unwrap();
        state.job = Some(Job(erased));
        state.count = count;
        state.next = 0;
        state.running = 0;
        self.inner.work.notify_all();
        // Work too, then wait for the rest.
        while state.next < state.count {
            let i = state.next;
            state.next += 1;
            state.running += 1;
            drop(state);
            job(i);
            state = self.inner.state.lock().unwrap();
            state.running -= 1;
        }
        while state.running > 0 {
            state = self.inner.done.wait(state).unwrap();
        }
        state.job = None;
    }
}

impl Drop for StdPool {
    fn drop(&mut self) {
        self.inner.state.lock().unwrap().quit = true;
        self.inner.work.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}
