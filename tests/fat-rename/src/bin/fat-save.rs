//! Saves files with the kernel's own FAT code (kernel/src/fat.rs) on a drive
//! in memory that loses its power after any number of its writes. Of those
//! it hadn't been told to make sure of yet (`flush`), any may have reached
//! the disk and any not: all combinations are tried, or many of them, drawn
//! by lot, where there are too many.
//!
//! Then each file must be whole, and hold what it did after one of its
//! saves: never some of one and some of another. And once a save has said
//! it's done, what it saved is there for good (Linux's `fsync` promises
//! that). Where pieces of a file are changed in place (kernel/src/fat/
//! change.rs), that's so once the volume has been opened again, which may
//! lose its power halfway too.
//!
//! Then the same with a drive that works on, but one of whose writes fails,
//! alone or with all after it.

extern crate alloc;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

#[path = "../../../../kernel/src/block.rs"]
#[allow(dead_code)]
mod block;
#[path = "../drive.rs"]
#[allow(dead_code)]
mod drive;
#[path = "../../../../kernel/src/fat.rs"]
#[allow(dead_code, unused_imports)]
mod fat;

/// The kernel's locks (there, who waits lets other threads run).
mod sync {
    pub use spin::Mutex;
}
/// The clock, for files' dates.
mod rtc {
    pub struct DateTime {
        pub year: u16,
        pub month: u8,
        pub day: u8,
        pub hour: u8,
        pub minute: u8,
        pub second: u8,
    }

    pub fn now() -> DateTime {
        DateTime { year: 2026, month: 12, day: 25, hour: 12, minute: 0, second: 0 }
    }
}

use block::BlockDevice;
use drive::{Drive, Fault, SECTORS, Sectors, mount, read};
use fat::Volume;

/// One thing done to a file.
enum Step {
    /// Written whole at once.
    Write(&'static str, Vec<u8>),
    /// Written a piece at a time, from its start or on its end.
    Stream(&'static str, Vec<u8>),
    Append(&'static str, Vec<u8>),
    /// These pieces changed where they are, and the file made as long.
    Change(&'static str, Vec<u8>, Vec<u32>),
    Remove(&'static str),
}

fn text(word: &str, bytes: usize) -> Vec<u8> {
    word.bytes().cycle().take(bytes).collect()
}

/// What `text(word, bytes)` is with `pieces` of it changed to `other`, and
/// what's added too.
fn changed(word: &str, bytes: usize, other: &str, pieces: &[u32], size: usize) -> Vec<u8> {
    let mut all = text(word, bytes);
    all.extend(text(other, size - bytes));
    for &piece in pieces {
        let at = piece as usize * fat::PIECE;
        let end = (at + fat::PIECE).min(size);
        all[at..end].copy_from_slice(&text(other, end - at));
    }
    all
}

const A: &str = "docs/data.db";
const B: &str = "docs/other.db";

fn cases() -> Vec<(&'static str, Vec<Step>)> {
    use Step::*;
    const K: usize = 1024;
    vec![
        ("a file written over", vec![Write(A, text("one ", 1500)), Write(A, text("TWO!", 1400))]),
        ("a file streamed over", vec![Stream(A, text("one ", 1500)), Stream(A, text("TWO!", 2600))]),
        ("a file made empty, and filled again", vec![Write(A, text("one ", 900)), Stream(A, Vec::new()), Stream(A, text("two ", 700))]),
        // (Clusters are 512 bytes here.)
        ("a line added to a file, three times", vec![Write(A, text("one ", 700)), Append(A, text("TWO!", 100)), Append(A, text("3333", 60)), Append(A, text("four", 40))]),
        ("more added to a file that ends where a cluster does", vec![Write(A, text("one ", 1024)), Append(A, text("TWO!", 1300)), Append(A, text("3333", 5))]),
        ("the first line added to an empty file", vec![Write(A, Vec::new()), Append(A, text("one ", 300)), Append(A, text("two ", 300))]),
        ("a file made, and left empty, and another beside it", vec![Stream(A, Vec::new()), Stream(B, text("uno ", 700)), Append(A, text("one ", 700))]),
        // (Another file gets the room the old contents had.)
        ("two files, saved in turn", vec![Write(A, text("one ", 1500)), Write(B, text("uno ", 1500)), Stream(A, text("TWO!", 1500)), Stream(B, text("DOS!", 1500)), Stream(A, text("3333", 1500))]),
        ("one deleted, and another written where it was", vec![Write(A, text("one ", 1500)), Write(B, text("uno ", 1500)), Remove(A), Stream(B, text("DOS!", 1500)), Stream(B, text("3333", 1500))]),
        ("pieces of a file changed where they are, twice", vec![
            Stream(A, text("one ", 20 * K)),
            Change(A, changed("one ", 20 * K, "TWO!", &[0], 20 * K), vec![0]),
            Change(A, changed("one ", 20 * K, "3333", &[0], 20 * K), vec![0]),
        ]),
        ("two pieces far apart, the last one short", vec![Stream(A, text("one ", 17 * K + 100)), Change(A, changed("one ", 17 * K + 100, "TWO!", &[1, 4], 17 * K + 100), vec![1, 4])]),
        ("a piece changed, and more added", vec![Stream(A, text("one ", 9 * K + 100)), Change(A, changed("one ", 9 * K + 100, "TWO!", &[0, 2], 13 * K), vec![0, 2])]),
        ("only added to, where a piece ends", vec![Stream(A, text("one ", 8 * K)), Change(A, changed("one ", 8 * K, "TWO!", &[], 9 * K), vec![])]),
        ("a piece changed, then the file written whole, and changed again", vec![
            Stream(A, text("one ", 8 * K)),
            Change(A, changed("one ", 8 * K, "TWO!", &[1], 8 * K), vec![1]),
            Stream(A, text("3333", 8 * K)),
            Change(A, changed("3333", 8 * K, "four", &[0], 8 * K), vec![0]),
        ]),
        ("two files changed in turn", vec![
            Stream(A, text("one ", 8 * K)),
            Stream(B, text("uno ", 8 * K)),
            Change(A, changed("one ", 8 * K, "TWO!", &[1], 8 * K), vec![1]),
            Change(B, changed("uno ", 8 * K, "DOS!", &[1], 8 * K), vec![1]),
            Remove(A),
        ]),
    ]
}

fn prepare(noted: bool) -> Arc<Sectors> {
    let drive = Drive::new(SECTORS, Arc::new(Sectors::new()), Fault::None);
    fat::format(&(drive.clone() as Arc<dyn BlockDevice>), "TEST").expect("the drive can be formatted");
    let volume = mount(&drive);
    volume.make_dir("docs").unwrap();
    volume.write("docs/before.txt", b"before").unwrap();
    // (Some notes are there, so that they aren't all writes there are.)
    if noted {
        volume.write(fat::NOTES, &vec![0; 32 * 1024]).unwrap();
    }
    Arc::new(drive.contents())
}

/// The volume on a drive that holds `sectors`, opened as Genesis does after
/// the power went; and the drive.
fn opened(sectors: Sectors) -> (Arc<Drive>, Arc<Volume>, fat::Result<bool>) {
    let drive = Drive::new(SECTORS, Arc::new(sectors), Fault::None);
    let volume = mount(&drive);
    let done = volume.finish_changes().map(|changed| changed.is_some());
    (drive, volume, done)
}

type Files = BTreeMap<&'static str, Vec<Option<Vec<u8>>>>;

fn run(step: &Step, volume: &Arc<Volume>) -> fat::Result<()> {
    let stream = |path: &str, data: &[u8], on_end: bool| {
        if volume.stat(path).is_err() {
            volume.create(path)?;
        }
        let mut writer = volume.writer(path, if on_end { u64::MAX } else { 0 })?;
        data.chunks(333).try_for_each(|piece| writer.write(piece))?;
        writer.finish()
    };
    match step {
        Step::Write(path, data) => volume.write(path, data),
        Step::Stream(path, data) => stream(path, data, false),
        Step::Append(path, data) => stream(path, data, true),
        // (As fs.rs's `FileEditor` does: written whole, if that fails.)
        Step::Change(path, data, pieces) => {
            let old = volume.stat(path)?.size as u64;
            let read = |at: u64, buffer: &mut [u8]| buffer.copy_from_slice(&data[at as usize..at as usize + buffer.len()]);
            volume.change(path, (old, data.len() as u64), pieces, read).or_else(|_| {
                stream(path, data, false)?;
                volume.written_whole(path);
                Ok(())
            })
        }
        Step::Remove(path) => volume.remove(path),
    }
}

/// What's wrong with a drive holding `sectors`, if anything: each file is to
/// hold one of the contents it had, from the one it had `at_least` on.
/// If the power went in the middle of a change, and `again` is said, it goes
/// again while that's gone on with.
fn wrong(sectors: Sectors, files: &Files, at_least: &BTreeMap<&str, usize>, again: bool) -> Option<String> {
    let start = Arc::new(sectors);
    let (drive, volume, done) = opened((*start).clone());
    if again && done == Ok(true) {
        let (writes, flushes) = {
            let state = drive.state.lock().unwrap();
            (state.writes.clone(), state.flushes.clone())
        };
        for end in 0..=writes.len() {
            let sure = flushes.iter().copied().filter(|&at| at <= end).max().unwrap_or(0);
            for reached in [0u64, u64::MAX, 0x5555_5555_5555_5555, 0xF0F0_F0F0_F0F0_F0F0, 0xFFFF_0000_FFFF_0000] {
                let mut sectors = (*start).clone();
                sectors.extend(writes[..sure].iter().copied());
                sectors.extend(writes[sure..end].iter().enumerate().filter(|(i, _)| reached & 1 << (i % 64) != 0).map(|(_, write)| *write));
                if let Some(problem) = wrong(sectors, files, at_least, false) {
                    return Some(format!("and again {end} writes into going on with it: {problem}"));
                }
            }
        }
    }
    if let Err(problem) = done {
        return Some(format!("what was being changed can't be gone on with: {problem}"));
    }
    amiss(&volume, files, at_least)
}

fn amiss(volume: &Arc<Volume>, files: &Files, at_least: &BTreeMap<&str, usize>) -> Option<String> {
    if read(volume, "docs/before.txt").as_deref() != Some(b"before") {
        return Some("docs/before.txt is lost, which wasn't touched".into());
    }
    files.iter().find_map(|(path, versions)| {
        let there = volume.stat(path).is_ok();
        let held = read(volume, path);
        if there && held.is_none() {
            return Some(format!("{path} can't be read"));
        }
        let least = at_least.get(path).copied().unwrap_or(0);
        match versions.iter().rposition(|version| *version == held) {
            Some(which) if which >= least => None,
            Some(which) => Some(format!("{path} is as after save {which}, but save {least} said it was done")),
            // (Being made, it's there empty first.)
            None if least == 0 && held.as_ref().is_some_and(Vec::is_empty) => None,
            None => {
                let held = held.unwrap_or_default();
                let start = String::from_utf8_lossy(&held[..held.len().min(8)]).into_owned();
                Some(format!("{path} is a mix: {} bytes, from {start:?}", held.len()))
            }
        }
    })
}

/// What the files hold after each of `steps`.
fn versions(steps: &[Step]) -> (Files, Vec<(&'static str, usize)>) {
    let (mut files, mut which) = (Files::new(), Vec::new());
    for step in steps {
        let (path, now) = match step {
            Step::Write(path, data) | Step::Stream(path, data) | Step::Change(path, data, _) => (*path, Some(data.clone())),
            Step::Append(path, data) => (*path, Some([files[path].last().unwrap().clone().unwrap(), data.clone()].concat())),
            Step::Remove(path) => (*path, None),
        };
        let versions = files.entry(path).or_insert_with(|| vec![None]);
        versions.push(now);
        which.push((path, versions.len() - 1));
    }
    (files, which)
}

/// The power goes.
fn cut(steps: &[Step], noted: bool, draw: &mut impl FnMut() -> u64) -> (String, Vec<String>) {
    let start = prepare(noted);
    let drive = Drive::new(SECTORS, start.clone(), Fault::None);
    let volume = mount(&drive);
    let (files, which) = versions(steps);
    let mut problems: Vec<String> = Vec::new();
    // After how many writes each step was said to be done.
    let mut done: Vec<(usize, &str, usize)> = Vec::new();
    for (step, (path, which)) in steps.iter().zip(which) {
        problems.extend(run(step, &volume).err().map(String::from));
        done.push((drive.state.lock().unwrap().writes.len(), path, which));
    }
    let (writes, flushes) = {
        let state = drive.state.lock().unwrap();
        (state.writes.clone(), state.flushes.clone())
    };
    let mut cuts = 0u64;
    for end in 0..=writes.len() {
        let sure = flushes.iter().copied().filter(|&at| at <= end).max().unwrap_or(0);
        let unsure = &writes[sure..end];
        // (Many alike, one after the other: not after each of them.)
        let last = flushes.contains(&end) || end == writes.len();
        if unsure.len() > 40 && end % 16 != 0 && !last {
            continue;
        }
        // (Done after the last write there is: it had returned by then,
        // unless more was to come.)
        let at_least: BTreeMap<&str, usize> = done.iter().filter(|(at, ..)| *at < end || *at == writes.len() && end == writes.len()).map(|&(_, path, which)| (path, which)).collect();
        let all = unsure.len() < 9;
        for number in 0..if all { 1u64 << unsure.len() } else { 2 * unsure.len().min(64) as u64 + 100 } {
            let count = unsure.len() as u64;
            let words = [draw(), draw()];
            let reached = |i: usize| match number {
                _ if all => number & 1 << i != 0,
                // (All but one, and only one, among them.)
                n if n < count => i as u64 != n,
                n if n < 2 * count => i as u64 == n - count,
                _ => words[i / 64 % 2].rotate_left((i / 128 * 7) as u32) & 1 << (i % 64) != 0,
            };
            let mut sectors = (*start).clone();
            sectors.extend(writes[..sure].iter().copied());
            sectors.extend(unsure.iter().enumerate().filter(|(i, _)| reached(*i)).map(|(_, write)| *write));
            cuts += 1;
            let again = number % 16 == 0;
            problems.extend(wrong(sectors, &files, &at_least, again).map(|p| {
                let which: String = (0..unsure.len()).map(|i| if reached(i) { '1' } else { '0' }).collect();
                format!("the power gone after write {end} of {}, of those since the last flush {which} on the disk: {p}", writes.len())
            }));
        }
    }
    (format!("{} writes, {} flushes, the power gone in {cuts} ways", writes.len(), flushes.len()), problems)
}

/// The drive fails.
fn fail(steps: &[Step], noted: bool) -> (String, Vec<String>) {
    let start = prepare(noted);
    let (files, which) = versions(steps);
    let mut problems = Vec::new();
    // Without a fault: how many writes there are.
    let drive = Drive::new(SECTORS, start.clone(), Fault::None);
    let volume = mount(&drive);
    steps.iter().for_each(|step| run(step, &volume).expect("the drive works"));
    let asked = drive.state.lock().unwrap().asked;
    for at in 0..asked {
        for fault in [Fault::Once(at), Fault::From(at)] {
            let drive = Drive::new(SECTORS, start.clone(), fault);
            let volume = mount(&drive);
            // (Whoever saves the file is told, and stops there.)
            let mut done: BTreeMap<&str, usize> = BTreeMap::new();
            let mut failed = false;
            for (step, (path, which)) in steps.iter().zip(&which) {
                if run(step, &volume).is_err() {
                    failed = true;
                    break;
                }
                done.insert(path, *which);
            }
            let how = if fault == Fault::Once(at) { "alone" } else { "and all after it" };
            let said = if failed { "said so" } else { "gone on after" };
            problems.extend(wrong(drive.contents(), &files, &done, true).map(|p| format!("write {at} failing, {how}, {said}: {p}")));
        }
    }
    (format!("a write failing in {} ways", 2 * asked), problems)
}

/// Goes through a case: what was done, and what was wrong.
fn go_through(steps: &[Step], seed: u64) -> (String, Vec<String>) {
    let mut lot = 0x2545_F491_4F6C_DD1Du64 ^ seed << 32;
    let mut draw = || {
        lot ^= lot << 13;
        lot ^= lot >> 7;
        lot ^= lot << 17;
        lot
    };
    let (cuts, mut problems) = cut(steps, true, &mut draw);
    let (faults, more) = fail(steps, true);
    problems.extend(more);
    // (The notes' file made: once is enough.)
    if steps.len() == 2 && matches!(steps[1], Step::Change(..)) {
        problems.extend(cut(steps, false, &mut draw).1);
    }
    (format!("{cuts}, {faults}"), problems)
}

fn main() {
    let cases = cases();
    // (A few at once, whichever is next.)
    let next = AtomicUsize::new(0);
    let done: Mutex<BTreeMap<usize, (String, Vec<String>)>> = Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let which = next.fetch_add(1, SeqCst)
                    && let Some((_, steps)) = cases.get(which)
                {
                    let found = go_through(steps, which as u64);
                    done.lock().unwrap().insert(which, found);
                }
            });
        }
    });
    let mut failed = 0;
    for ((what, _), (did, problems)) in cases.iter().zip(done.into_inner().unwrap().into_values()) {
        failed += problems.len();
        println!("{} {what}: {did}", if problems.is_empty() { "ok  " } else { "FAIL" });
        for problem in problems.iter().take(3) {
            println!("       {problem}");
        }
        if problems.len() > 3 {
            println!("       ... and {} more", problems.len() - 3);
        }
    }
    println!("fat-save: {}", if failed == 0 && next.into_inner() >= cases.len() { "PASS" } else { "FAIL" });
    std::process::exit((failed != 0) as i32);
}
