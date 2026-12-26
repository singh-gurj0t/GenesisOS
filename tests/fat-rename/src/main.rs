//! Moves and replaces files with the kernel's own FAT code (kernel/src/fat.rs)
//! on a drive in memory that fails, or loses its power, at every step there
//! is, one after another, and looks at what's left.
//!
//! - The power goes after any number of the writes. Of those the drive hadn't
//!   been told to make sure of yet (`flush`), any may have reached the disk
//!   and any not, whatever their order: all combinations are tried.
//! - One write fails, and those after it work again.
//! - One write fails, and so does every one after it.
//!
//! Then there must be a whole file at the new name (the old one or the new),
//! the file being moved must be at one of its two names, whole, and so must
//! the one it replaces if it's to be kept. And if moving it said it failed,
//! and the drive works again, everything is as it was.
//!
//! All that again with files that have companions (their attributes, see
//! fat.rs's `companion`): the same must hold, and once it's done, each
//! companion is with its file. The power going, or the drive failing, may
//! lose them, but never leaves one in two places, or only part of one.

extern crate alloc;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[path = "../../../kernel/src/block.rs"]
#[allow(dead_code)]
mod block;
#[path = "../../../kernel/src/fat.rs"]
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
        DateTime { year: 2026, month: 12, day: 23, hour: 12, minute: 0, second: 0 }
    }
}

use block::{BlockDevice, SECTOR_SIZE};
use fat::Volume;

type Sectors = BTreeMap<u64, [u8; SECTOR_SIZE]>;

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    /// This write fails, or this one and all after it.
    Once(usize),
    From(usize),
}

/// A drive in memory: what's on it, and the writes since it was made, with
/// how many of them each `flush` made sure of.
struct Drive {
    sectors: u64,
    state: Mutex<State>,
}

struct State {
    start: Arc<Sectors>,
    now: Sectors,
    writes: Vec<(u64, [u8; SECTOR_SIZE])>,
    /// Before which writes there was a flush.
    flushes: Vec<usize>,
    asked: usize,
    fault: Fault,
}

impl Drive {
    fn new(sectors: u64, start: Arc<Sectors>, fault: Fault) -> Arc<Drive> {
        let state = State { start, now: Sectors::new(), writes: Vec::new(), flushes: Vec::new(), asked: 0, fault };
        Arc::new(Drive { sectors, state: Mutex::new(state) })
    }

    /// Everything on it now.
    fn contents(&self) -> Sectors {
        let state = self.state.lock().unwrap();
        let mut all = (*state.start).clone();
        all.extend(state.now.iter().map(|(&at, data)| (at, *data)));
        all
    }
}

impl BlockDevice for Drive {
    fn sectors(&self) -> u64 {
        self.sectors
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> block::Result<()> {
        block::check_range(lba, buffer.len(), self.sectors)?;
        let state = self.state.lock().unwrap();
        for (i, sector) in buffer.chunks_mut(SECTOR_SIZE).enumerate() {
            let at = lba + i as u64;
            sector.copy_from_slice(state.now.get(&at).or_else(|| state.start.get(&at)).unwrap_or(&[0; SECTOR_SIZE]));
        }
        Ok(())
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> block::Result<()> {
        block::check_range(lba, buffer.len(), self.sectors)?;
        let mut state = self.state.lock().unwrap();
        let which = state.asked;
        state.asked += 1;
        if matches!(state.fault, Fault::Once(at) if at == which) || matches!(state.fault, Fault::From(at) if at <= which) {
            return Err("the drive failed");
        }
        for (i, sector) in buffer.chunks(SECTOR_SIZE).enumerate() {
            let sector: [u8; SECTOR_SIZE] = sector.try_into().unwrap();
            state.now.insert(lba + i as u64, sector);
            state.writes.push((lba + i as u64, sector));
        }
        Ok(())
    }

    fn flush(&self) -> block::Result<()> {
        let mut state = self.state.lock().unwrap();
        let done = state.writes.len();
        state.flushes.push(done);
        Ok(())
    }
}

/// What's moved where.
struct Case {
    what: &'static str,
    from: &'static str,
    to: &'static str,
    /// There's a file at `to` to replace, kept at this path if it's said.
    replaces: bool,
    aside: Option<&'static str>,
}

const CASES: [Case; 8] = [
    Case { what: "a file, to a new name", from: "docs/one.txt", to: "docs/two.txt", replaces: false, aside: None },
    Case {
        what: "a file, between names so long they take sectors",
        from: "docs/a name so long that its parts are in more than one sector of its folder, however it is laid out there, as they would be for a page saved from the web with its whole title.txt",
        to: "docs/another name so long that its parts are in more than one sector of its folder, however it is laid out there, as they would be for a page saved from the web with its whole title.txt",
        replaces: false,
        aside: None,
    },
    Case { what: "a file, to another folder", from: "docs/one.txt", to: "other/one.txt", replaces: false, aside: None },
    Case { what: "a file, to the full top folder", from: "docs/one.txt", to: "one that is new here.txt", replaces: false, aside: None },
    Case { what: "a file, over another", from: "docs/notes.tmp", to: "docs/notes.txt", replaces: true, aside: None },
    Case { what: "a file, over another in another folder", from: "docs/notes.tmp", to: "other/My notes.txt", replaces: true, aside: None },
    Case { what: "a file, over one that's open", from: "docs/notes.tmp", to: "docs/notes.txt", replaces: true, aside: Some(".genesis-replaced-7") },
    Case { what: "a file, over one that's open, kept in its folder", from: "docs/notes.tmp", to: "docs/notes.txt", replaces: true, aside: Some("docs/.genesis-replaced-7") },
];

const SECTORS: u64 = 70_000;

fn mount(drive: &Arc<Drive>) -> Arc<Volume> {
    Arc::new(Volume::mount(drive.clone()).expect("the drive can be opened"))
}

fn read(volume: &Arc<Volume>, path: &str) -> Option<Vec<u8>> {
    let mut reader = volume.reader(path).ok()?;
    let mut data = vec![0; reader.size() as usize];
    let mut done = 0;
    while done < data.len() {
        match reader.read_at(done as u64, &mut data[done..]) {
            Ok(0) | Err(_) => return None,
            Ok(count) => done += count,
        }
    }
    Some(data)
}

fn text(word: &str, times: usize) -> Vec<u8> {
    word.repeat(times).into_bytes()
}

/// The path of the companion of the file at `path`.
fn beside(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((folder, name)) => format!("{folder}/{}", fat::companion(name).unwrap()),
        None => fat::companion(path).unwrap(),
    }
}

/// A drive with the files `case` needs, among others: with companions, if
/// they're to have them.
fn prepare(case: &Case, companions: bool) -> Arc<Sectors> {
    let drive = Drive::new(SECTORS, Arc::new(Sectors::new()), Fault::None);
    fat::format(&(drive.clone() as Arc<dyn BlockDevice>), "TEST").expect("the drive can be formatted");
    let volume = mount(&drive);
    volume.make_dir("docs").unwrap();
    volume.make_dir("other").unwrap();
    // (With these the top folder's clusters are full, but for one slot of 32:
    // anything new there makes it grow.)
    for i in 0..13 {
        volume.write(&format!("F{i}"), b"x").unwrap();
    }
    volume.write("docs/before.txt", b"before").unwrap();
    volume.write(case.from, &text("new", 700)).unwrap();
    if case.replaces {
        volume.write(case.to, &text("old", 900)).unwrap();
    }
    if companions {
        volume.write(&beside(case.from), &text("its", 300)).unwrap();
        // (One a file left that's gone, deleted by another system say, isn't
        // the new one's.)
        volume.write(&beside(case.to), &text("was", 200)).unwrap();
    }
    volume.write("docs/after.txt", b"after").unwrap();
    Arc::new(drive.contents())
}

/// What's wrong with the companions, once all's done as it should be.
fn astray(case: &Case, volume: &Arc<Volume>) -> Option<String> {
    let (its, was) = (Some(text("its", 300)), Some(text("was", 200)));
    let aside = case.aside.and_then(|path| read(volume, &beside(path)));
    let right = read(volume, &beside(case.from)).is_none() && read(volume, &beside(case.to)) == its && (case.aside.is_none() || aside == was);
    (!right).then(|| String::from("a companion isn't with its file"))
}

/// Whether the companion moved is in two places, or one's there in part.
fn doubled(case: &Case, volume: &Arc<Volume>) -> Option<String> {
    let (its, was) = (text("its", 300), text("was", 200));
    let mut moved = 0;
    for path in [Some(case.from), Some(case.to), case.aside].into_iter().flatten().filter(|path| fits(path)) {
        let path = beside(path);
        if volume.stat(&path).is_err() {
            continue;
        }
        match read(volume, &path) {
            Some(data) if data == its => moved += 1,
            Some(data) if data == was => {}
            _ => return Some(format!("what's at {path} isn't whole")),
        }
    }
    (moved > 1).then(|| String::from("a companion is in two places"))
}

fn run(case: &Case, volume: &Arc<Volume>) -> fat::Result<()> {
    if case.replaces { volume.replace(case.from, case.to, case.aside) } else { volume.move_entry(case.from, case.to) }
}

/// What's wrong with a drive holding `sectors`, if anything: `done` is what
/// moving the file said, if the drive went on working after it.
fn wrong(case: &Case, sectors: Sectors, done: Option<bool>) -> Option<String> {
    let volume = mount(&Drive::new(SECTORS, Arc::new(sectors), Fault::None));
    problem(case, &volume, done)
}

fn problem(case: &Case, volume: &Arc<Volume>, done: Option<bool>) -> Option<String> {
    if let Some(problem) = doubled(case, volume) {
        return Some(problem);
    }
    let (new, old) = (text("new", 700), text("old", 900));
    let (from, to) = (read(volume, case.from), read(volume, case.to));
    let aside = case.aside.and_then(|path| read(volume, path));
    let said = |data: &Option<Vec<u8>>| match data {
        None => "nothing",
        Some(data) if *data == new => "the new one",
        Some(data) if *data == old => "the old one",
        Some(_) => "something else",
    };
    let all = format!("at the old name {}, at the new one {}, aside {}", said(&from), said(&to), said(&aside));
    let is = |data: &Option<Vec<u8>>, what: &Vec<u8>| data.as_ref() == Some(what);
    if !is(&from, &new) && !is(&to, &new) {
        return Some(format!("the file moved is lost: {all}"));
    }
    if case.replaces && !is(&to, &new) && !is(&to, &old) {
        return Some(format!("there's no whole file at the new name: {all}"));
    }
    if case.aside.is_some() && !is(&to, &old) && !is(&aside, &old) {
        return Some(format!("the file replaced is lost: {all}"));
    }
    for (path, held) in [("docs/before.txt", "before"), ("docs/after.txt", "after"), ("F3", "x")] {
        if read(volume, path).as_deref() != Some(held.as_bytes()) {
            return Some(format!("{path} is lost, which wasn't moved"));
        }
    }
    match done {
        None => None,
        Some(true) if from.is_none() && is(&to, &new) && (case.aside.is_none() || is(&aside, &old)) => None,
        Some(true) => Some(format!("said to be done, but: {all}")),
        Some(false) if is(&from, &new) && aside.is_none() && if case.replaces { is(&to, &old) } else { to.is_none() } => None,
        Some(false) => Some(format!("said to have failed, but it isn't as it was: {all}")),
    }
}

/// Whether the name in `path` leaves room for a companion's.
fn fits(path: &str) -> bool {
    fat::companion(path.rsplit('/').next().unwrap()).is_some()
}

fn main() {
    let mut failed = 0;
    for (case, companions) in CASES.iter().map(|case| (case, false)).chain(CASES.iter().map(|case| (case, true)).filter(|(case, _)| fits(case.from) && fits(case.to))) {
        let start = prepare(case, companions);
        // Without a fault: how many writes there are.
        let drive = Drive::new(SECTORS, start.clone(), Fault::None);
        let volume = mount(&drive);
        let done = run(case, &volume);
        let mut problems: Vec<String> = Vec::new();
        problems.extend(done.err().map(String::from));
        problems.extend(problem(case, &volume, Some(true)));
        problems.extend(wrong(case, drive.contents(), Some(true)));
        if companions {
            problems.extend(astray(case, &volume));
            problems.extend(astray(case, &mount(&Drive::new(SECTORS, Arc::new(drive.contents()), Fault::None))));
        }
        let (writes, flushes, asked) = {
            let state = drive.state.lock().unwrap();
            (state.writes.clone(), state.flushes.clone(), state.asked)
        };

        // The power goes after `end` writes.
        let mut cuts = 0;
        for end in 0..=writes.len() {
            let sure = flushes.iter().copied().filter(|&at| at <= end).max().unwrap_or(0);
            let unsure = &writes[sure..end];
            assert!(unsure.len() < 16, "too many combinations");
            for reached in 0..1u32 << unsure.len() {
                let mut sectors = (*start).clone();
                sectors.extend(writes[..sure].iter().copied());
                sectors.extend(unsure.iter().enumerate().filter(|(i, _)| reached & 1 << i != 0).map(|(_, write)| *write));
                cuts += 1;
                problems.extend(wrong(case, sectors, None).map(|p| format!("the power gone after write {end}, of those since the last flush {reached:b} on the disk: {p}")));
            }
        }

        // The drive fails.
        for at in 0..asked {
            for fault in [Fault::Once(at), Fault::From(at)] {
                let drive = Drive::new(SECTORS, start.clone(), fault);
                let volume = mount(&drive);
                let done = run(case, &volume).is_ok();
                let how = if fault == Fault::Once(at) { "alone" } else { "and all after it" };
                // (Failing for good, it can't be put back as it was, but
                // nothing may be lost.)
                let told = (done || fault == Fault::Once(at)).then_some(done);
                problems.extend(wrong(case, drive.contents(), told).map(|p| format!("write {at} failing, {how}: {p}")));
                // As this volume sees it, once the drive works again.
                drive.state.lock().unwrap().fault = Fault::None;
                problems.extend(problem(case, &volume, told).map(|p| format!("write {at} failing, {how}, then read again: {p}")));
            }
        }
        failed += problems.len();
        let with = if companions { ", with attributes" } else { "" };
        println!("{} {}{with}: {} writes, the power gone in {cuts} ways, the drive failing in {}", if problems.is_empty() { "ok  " } else { "FAIL" }, case.what, writes.len(), asked * 2);
        for problem in problems.iter().take(5) {
            println!("       {problem}");
        }
        if problems.len() > 5 {
            println!("       ... and {} more", problems.len() - 5);
        }
    }
    println!("fat-rename: {}", if failed == 0 { "PASS" } else { "FAIL" });
    std::process::exit((failed != 0) as i32);
}
