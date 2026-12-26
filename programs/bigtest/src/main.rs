//! Checks files read and written a piece at a time, and memory going back.
//!
//! - `bigtest write PATH MIB`: writes a file of MIB mebibytes of a known
//!   pattern a mebibyte at a time (checking it can't be read meanwhile),
//!   then reads it back whole and at scattered places.
//! - `bigtest verify PATH MIB [EXTRA]`: reads it back (MIB mebibytes and
//!   EXTRA bytes more).
//! - `bigtest append PATH MIB EXTRA`: adds EXTRA bytes of the pattern to a
//!   file of MIB mebibytes, then reads the end back.
//! - `bigtest busy PATH`: checks a file open for reading can't be deleted
//!   or replaced, and a replaced file stays as it was until closed.
//! - `bigtest memory`: checks big blocks go back to the kernel, come back
//!   zero-filled, and grow where they are.
//! - `bigtest race PATH`: one thread gives back a buffer while another's
//!   system call is reading a file into it, many times over: the kernel
//!   must go on.
//! - `bigtest encrypt PASSWORD`: turns on encryption for the data drive
//!   (for a copy of the test disk: it can't be turned off).
//! - `bigtest sealed PATH BYTES`: checks a file of BYTES is kept sealed
//!   in pieces: its size on the drive is the header, BYTES, and a tag for
//!   each 64 KiB piece.
//!
//! Each prints what it checked and ends with `bigtest: PASS` or
//! `bigtest: FAIL`.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::alloc::{Layout, alloc, dealloc};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

use genesis::{File, println};

genesis::entry!(main);

const MIB: u64 = 1 << 20;

/// The pattern's byte at `position`.
fn byte_at(position: u64) -> u8 {
    let word = (position / 4) as u32;
    let value = word.wrapping_mul(2_654_435_761) ^ (word >> 11);
    value.to_le_bytes()[(position % 4) as usize]
}

fn fill(buffer: &mut [u8], start: u64) {
    for (i, byte) in buffer.iter_mut().enumerate() {
        *byte = byte_at(start + i as u64);
    }
}

/// Where `buffer`, read from `start`, first differs from the pattern.
fn first_wrong(buffer: &[u8], start: u64) -> Option<u64> {
    buffer.iter().enumerate().find(|&(i, &b)| b != byte_at(start + i as u64)).map(|(i, _)| start + i as u64)
}

struct Checks {
    failed: bool,
}

impl Checks {
    fn check(&mut self, ok: bool, what: &str) {
        println!("bigtest: {} {what}", if ok { "ok  " } else { "FAIL" });
        self.failed |= !ok;
    }
}

fn main() {
    let args: Vec<&str> = genesis::args().split_whitespace().collect();
    let mut checks = Checks { failed: false };
    let number = |i: usize| args.get(i).and_then(|a| a.parse::<u64>().ok()).unwrap_or(0);
    match args.first().copied() {
        Some("write") => write(&mut checks, args[1], number(2)),
        Some("verify") => verify(&mut checks, args[1], number(2) * MIB + number(3)),
        Some("append") => append(&mut checks, args[1], number(2) * MIB, number(3)),
        Some("busy") => busy(&mut checks, args[1]),
        Some("memory") => memory(&mut checks),
        Some("race") => race(&mut checks, args[1]),
        Some("encrypt") => encrypt(&mut checks, args.get(1).copied().unwrap_or("")),
        Some("sealed") => sealed(&mut checks, args[1], number(2)),
        _ => {
            println!("bigtest write|verify|append|busy|memory|race|encrypt|sealed ...");
            return;
        }
    }
    println!("bigtest: {}", if checks.failed { "FAIL" } else { "PASS" });
}

fn ms_since(start: u64) -> u64 {
    genesis::uptime_ms() - start
}

fn write(checks: &mut Checks, path: &str, mib: u64) {
    let started = genesis::uptime_ms();
    let mut file = match File::create(path) {
        Ok(file) => file,
        Err(problem) => return checks.check(false, &format!("create {path}: {}", problem.message())),
    };
    let mut piece = vec![0u8; MIB as usize];
    let mut wrote = true;
    for i in 0..mib {
        fill(&mut piece, i * MIB);
        if let Err(problem) = file.write_bytes(&piece) {
            println!("bigtest: writing at {} MiB: {}", i, problem.message());
            wrote = false;
            break;
        }
        if i == mib / 2 {
            checks.check(File::open(path).is_err(), "a file being written can't be opened to read");
            checks.check(file.size().ok() == Some((i + 1) * MIB), "its size so far");
        }
    }
    let closed = file.close();
    checks.check(wrote && closed.is_ok(), &format!("wrote {mib} MiB in pieces ({} ms)", ms_since(started)));
    verify(checks, path, mib * MIB);
}

fn verify(checks: &mut Checks, path: &str, size: u64) {
    let started = genesis::uptime_ms();
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(problem) => return checks.check(false, &format!("open {path}: {}", problem.message())),
    };
    checks.check(file.size().ok() == Some(size), &format!("size {size} (it says {:?})", file.size().ok()));
    let mut piece = vec![0u8; MIB as usize];
    let mut at = 0;
    let mut wrong = None;
    while at < size {
        let got = file.read_full(&mut piece).unwrap_or(0);
        if got == 0 {
            break;
        }
        wrong = wrong.or(first_wrong(&piece[..got], at));
        at += got as u64;
    }
    checks.check(at == size && wrong.is_none(), &format!("read {at} bytes back, {} ({} ms)", wrong.map_or(String::from("all right"), |w| format!("wrong at {w}")), ms_since(started)));
    // Scattered places, across clusters and pieces, and the very end.
    let mut places = Vec::new();
    let mut seed = 12345u64;
    for _ in 0..40 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        places.push((seed >> 20) % size.max(1));
    }
    places.extend([0, 1, 1023, 1024, 65535, 65536, 65537, size.saturating_sub(1), size.saturating_sub(3000)]);
    let mut all_right = true;
    let mut small = vec![0u8; 3000];
    for &place in &places {
        let want = (size - place.min(size)).min(small.len() as u64) as usize;
        let ok = file.seek(place).is_ok() && file.read_full(&mut small).ok() == Some(want) && first_wrong(&small[..want], place).is_none();
        if !ok {
            println!("bigtest: wrong reading 3000 bytes at {place}");
        }
        all_right &= ok;
    }
    checks.check(all_right, &format!("read at {} scattered places", places.len()));
}

fn append(checks: &mut Checks, path: &str, size: u64, extra: u64) {
    let started = genesis::uptime_ms();
    let mut data = vec![0u8; extra as usize];
    fill(&mut data, size);
    let done = File::append(path).and_then(|mut file| {
        file.write_bytes(&data)?;
        file.close()
    });
    checks.check(done.is_ok(), &format!("appended {extra} bytes ({} ms)", ms_since(started)));
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(problem) => return checks.check(false, &format!("open {path}: {}", problem.message())),
    };
    checks.check(file.size().ok() == Some(size + extra), "the size after");
    let from = size.saturating_sub(70_000);
    let mut end = vec![0u8; (size + extra - from) as usize];
    let ok = file.seek(from).is_ok() && file.read_full(&mut end).ok() == Some(end.len()) && first_wrong(&end, from).is_none();
    checks.check(ok, "the old end and what was added read back");
}

fn busy(checks: &mut Checks, path: &str) {
    let reading = File::open(path);
    checks.check(reading.is_ok(), "opened to read");
    checks.check(genesis::delete(path).is_err(), "can't be deleted while it's open");
    checks.check(File::create(path).is_err(), "can't be replaced while it's open");
    drop(reading);
    let mut replacing = match File::create(path) {
        Ok(file) => file,
        Err(problem) => return checks.check(false, &format!("replace {path}: {}", problem.message())),
    };
    let _ = replacing.write_bytes(b"hello");
    checks.check(genesis::delete(path).is_err(), "can't be deleted while it's being written");
    drop(replacing);
    let after = genesis::read_file(path);
    checks.check(after.as_deref().ok() == Some(b"hello".as_slice()), "replaced once closed");
    checks.check(genesis::delete(path).is_ok(), "deleted once closed");
}

/// The memory the computer has in use, in MiB.
fn used() -> u64 {
    genesis::system_info().lines().find_map(|line| line.strip_prefix("memory_used=")?.parse().ok()).unwrap_or(0)
}

fn memory(checks: &mut Checks) {
    let before = used();
    let mut big = vec![0u8; 96 << 20];
    big.iter_mut().step_by(4096).for_each(|b| *b = 1);
    let with = used();
    drop(big);
    let after = used();
    checks.check(with >= before + 90 && after + 90 <= with, &format!("96 MiB went back (in use: {before}, {with}, then {after} MiB)"));

    // Many middle-sized blocks: a few are kept for reuse, the rest go back.
    let before = used();
    let blocks: Vec<Vec<u8>> = (0..64).map(|i| vec![i as u8; 1 << 20]).collect();
    let with = used();
    let intact = blocks.iter().enumerate().all(|(i, b)| b.iter().all(|&x| x == i as u8));
    drop(blocks);
    let after = used();
    checks.check(intact && after + 40 <= with, &format!("64 blocks of 1 MiB went back but a few ({before}, {with}, then {after} MiB)"));

    // A reused block is zero-filled when asked for so.
    let mut dirty = vec![0xAAu8; 8 << 20];
    dirty[12345] = 7;
    drop(dirty);
    let clean = vec![0u8; 8 << 20];
    checks.check(clean.iter().all(|&b| b == 0), "a reused block came zero-filled");
    drop(clean);

    // Growing a block where it is.
    let mut grown: Vec<u8> = Vec::with_capacity(300 << 10);
    let mut moves = 0;
    let mut last = grown.as_ptr();
    for i in 0..(40u32 << 20) {
        grown.push(byte_at(i as u64));
        if grown.as_ptr() != last {
            moves += 1;
            last = grown.as_ptr();
        }
    }
    checks.check(first_wrong(&grown, 0).is_none(), &format!("grew a block to 40 MiB, moving it {moves} times"));
    drop(grown);

    // Lots of programs' worth: what's given back can be had again.
    let mut ok = true;
    for _ in 0..20 {
        let block = vec![1u8; 64 << 20];
        ok &= block[(64 << 20) - 1] == 1;
    }
    checks.check(ok, "64 MiB had and given back 20 times");
}

/// A buffer shared between the threads of `race`.
static BUFFER: AtomicUsize = AtomicUsize::new(0);
static READING: AtomicBool = AtomicBool::new(false);
static ROUNDS: AtomicUsize = AtomicUsize::new(0);
static DONE: AtomicBool = AtomicBool::new(false);
const RACE_BYTES: usize = 32 << 20;

fn race(checks: &mut Checks, path: &str) {
    let layout = Layout::from_size_align(RACE_BYTES, 4096).unwrap();
    let path_owned = String::from(path);
    let reader = genesis::thread::spawn(move || {
        let Ok(mut file) = File::open(&path_owned) else {
            DONE.store(true, SeqCst);
            return None;
        };
        let mut faults = 0;
        let mut round = 0;
        while round < 150 {
            let buffer = BUFFER.load(SeqCst);
            if buffer == 0 {
                genesis::yield_now();
                continue;
            }
            round += 1;
            let _ = file.seek((round as u64 * 7 * MIB) % (90 * MIB));
            READING.store(true, SeqCst);
            // Read into the buffer, which the other thread may give back
            // part way: the system call must still finish (failing, if
            // the buffer went first).
            let target = unsafe { core::slice::from_raw_parts_mut(buffer as *mut u8, MIB as usize) };
            if file.read(target).is_err() {
                faults += 1;
            }
            READING.store(false, SeqCst);
            ROUNDS.fetch_add(1, SeqCst);
            // Never touched again here: it may be gone.
            BUFFER.store(0, SeqCst);
        }
        DONE.store(true, SeqCst);
        Some(faults)
    });
    let mut given_back = 0;
    while !DONE.load(SeqCst) {
        let buffer = unsafe { alloc(layout) };
        if buffer.is_null() {
            break;
        }
        BUFFER.store(buffer as usize, SeqCst);
        // Give it back as soon as the read starts (or soon after).
        let waited = genesis::uptime_ms();
        while !READING.load(SeqCst) && BUFFER.load(SeqCst) != 0 && genesis::uptime_ms() - waited < 50 && !DONE.load(SeqCst) {
            core::hint::spin_loop();
        }
        for _ in 0..(given_back % 7) * 500 {
            core::hint::spin_loop();
        }
        unsafe { dealloc(buffer, layout) };
        given_back += 1;
        while BUFFER.load(SeqCst) != 0 && !DONE.load(SeqCst) {
            core::hint::spin_loop();
        }
    }
    let faults = reader.join();
    // (A read whose buffer went before it finished fails: "bad memory
    // address".)
    let failed = faults.unwrap_or(0);
    checks.check(faults.is_some(), &format!("{} reads into buffers given back under them ({given_back} given back, {failed} of the reads failed for it); the kernel went on", ROUNDS.load(SeqCst)));
}

fn encrypt(checks: &mut Checks, password: &str) {
    checks.check(genesis::encrypt_files(password).is_ok(), "turned encryption on");
    let started = genesis::uptime_ms();
    while genesis::files_encryption().contains("working") && genesis::uptime_ms() - started < 600_000 {
        genesis::sleep(200);
    }
    let state = genesis::files_encryption();
    checks.check(state.contains("state=on"), &format!("everything sealed ({} ms): {}", ms_since(started), state.trim().replace('\n', ", ")));
}

fn sealed(checks: &mut Checks, path: &str, bytes: u64) {
    let (folder, name) = path.rsplit_once('/').unwrap_or((".", path));
    let mut buffer = vec![0u8; 64 * 1024];
    let stored = genesis::list(folder, &mut buffer).ok().and_then(|mut entries| entries.find(|e| e.name == name).map(|e| e.size));
    let expected = 16 + bytes + bytes.div_ceil(64 * 1024).max(1) * 16;
    checks.check(stored == Some(expected), &format!("{path} is {stored:?} bytes on the drive, {expected} sealed in pieces"));
}
