//! Who's to hear what's done to files and folders: a `Watcher` (what a
//! Linux program's inotify descriptor is: see linux/inotify.rs) watches some
//! of them, and what's done to one, or to something in a folder it watches,
//! waits in it to be read, whoever did it: a Linux program, one of
//! Genesis's own, or Files.
//!
//! What's watched is found by its place, as claims are (`use_key`), and is
//! watched on where it's moved, as on Linux; a file deleted while it's open,
//! until it's gone. What's done is told by whoever does it, here in `fs` and
//! in `files`, once it's done: with nothing watched, that costs a look at a
//! number.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Bound;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};

use super::{Mount, of_use, past, resolve, use_key};
use crate::fat;
use crate::scheduler::{self, ThreadId};
use crate::sync::Mutex;

// What's done, by Linux's numbers for it (inotify's IN_...).
pub const READ: u32 = 0x1;
pub const CHANGED: u32 = 0x2;
/// Its attributes or its time were set, or a name it had is gone.
pub const ATTRIBUTES: u32 = 0x4;
pub const CLOSED_WRITTEN: u32 = 0x8;
pub const CLOSED: u32 = 0x10;
pub const OPENED: u32 = 0x20;
/// Moved out of the folder, and into it.
pub const MOVED_FROM: u32 = 0x40;
pub const MOVED_TO: u32 = 0x80;
pub const MADE: u32 = 0x100;
pub const DELETED: u32 = 0x200;
/// What's watched was itself deleted, or moved.
pub const SELF_DELETED: u32 = 0x400;
pub const SELF_MOVED: u32 = 0x800;
/// Its drive was taken out.
pub const UNMOUNTED: u32 = 0x2000;
/// More was done than there was room for: some of it isn't told.
pub const LOST: u32 = 0x4000;
/// It's watched no more: nothing follows.
pub const ENDED: u32 = 0x8000;
/// (Said with the others) of a folder.
pub const FOLDER: u32 = 0x4000_0000;
/// (Asked for with the others) only the first thing done is told.
pub const ONCE: u32 = 0x8000_0000;

/// All that may be asked for.
pub const ALL: u32 = 0xFFF;

/// The most that waits to be read, and the most one watches, and all do
/// (Linux's usual limits).
const MAX_WAITING: usize = 16384;
const MAX_WATCHED: usize = 8192;
const MAX_ALL: usize = 65536;

/// Something that was done.
pub struct Event {
    /// The watch it's told for (-1: for none, `LOST`).
    pub id: i32,
    pub what: u32,
    /// The same for the two halves of a move, else 0.
    pub pair: u32,
    /// What it was done to, in the folder watched; nothing, if that's what
    /// is watched itself.
    pub name: String,
}

/// Someone who watches: when it's let go of, its watches are too.
pub struct Watcher(Arc<Inbox>);

/// What a watcher is told.
struct Inbox(Mutex<Told>);

struct Told {
    events: VecDeque<Event>,
    /// The places (keys) it watches, by the watches' numbers.
    places: BTreeMap<i32, String>,
    /// The last number given.
    last: i32,
    waiting: Vec<ThreadId>,
}

struct Watch {
    inbox: Arc<Inbox>,
    id: i32,
    wants: u32,
}

type Watches = BTreeMap<String, Vec<Watch>>;

/// Every watch, by the key of what's watched. Taken after this layer's other
/// locks, and before an inbox's.
static WATCHES: Mutex<Watches> = Mutex::new(BTreeMap::new());
/// How many there are.
static COUNT: AtomicUsize = AtomicUsize::new(0);
static NEXT_PAIR: AtomicU32 = AtomicU32::new(1);

/// Whether anything is watched.
fn any() -> bool {
    COUNT.load(SeqCst) != 0
}

/// Why something can't be watched.
pub const TOO_MANY: &str = "too many files are watched";
pub const ALREADY: &str = "that's watched already";

/// What to do about something the watcher watches already.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Again {
    /// It's watched for this instead, or too.
    Instead,
    Too,
    /// (`ALREADY`.)
    Refuse,
}

impl Watcher {
    pub fn new() -> Watcher {
        Watcher(Arc::new(Inbox(Mutex::new(Told { events: VecDeque::new(), places: BTreeMap::new(), last: 0, waiting: Vec::new() }))))
    }

    /// Watches what's at `path`, for what it `wants` to hear of: the watch's
    /// number (the one it has, if it's watched already). What isn't on a
    /// drive (/dev, say) may be watched too; nothing's told of it.
    pub fn watch(&self, path: &str, wants: u32, again: Again) -> super::Result<i32> {
        let key = match resolve(path) {
            Ok((mount, inner)) => use_key(&mount, &inner),
            // (No drive's key.)
            Err(_) => format!("\0{path}"),
        };
        let mut all = WATCHES.lock();
        if let Some(watch) = all.get_mut(&key).and_then(|here| here.iter_mut().find(|w| Arc::ptr_eq(&w.inbox, &self.0))) {
            watch.wants = match again {
                Again::Instead => wants,
                Again::Too => watch.wants | wants,
                Again::Refuse => return Err(ALREADY),
            };
            return Ok(watch.id);
        }
        let mut told = self.0.0.lock();
        if told.places.len() >= MAX_WATCHED || COUNT.load(SeqCst) >= MAX_ALL {
            return Err(TOO_MANY);
        }
        let id = told.last.checked_add(1).ok_or(TOO_MANY)?;
        told.last = id;
        told.places.insert(id, key.clone());
        all.entry(key).or_default().push(Watch { inbox: self.0.clone(), id, wants });
        COUNT.fetch_add(1, SeqCst);
        Ok(id)
    }

    /// Ends the watch with the number `id`. False if there's none.
    pub fn end(&self, id: i32) -> bool {
        let mut all = WATCHES.lock();
        let Some(key) = self.0.0.lock().places.get(&id).cloned() else { return false };
        end(&mut all, &key, |watch| watch.id == id && Arc::ptr_eq(&watch.inbox, &self.0));
        true
    }

    /// Hands what waits to be read to `take`, one event after the other,
    /// till it won't take one (that one stays): how many it took. None if
    /// nothing waits: then the running thread is woken once something does.
    pub fn read(&self, mut take: impl FnMut(&Event) -> bool) -> Option<usize> {
        let mut told = self.0.0.lock();
        if told.events.is_empty() {
            note(&mut told.waiting);
            return None;
        }
        let mut count = 0;
        while told.events.front().is_some_and(&mut take) {
            told.events.pop_front();
            count += 1;
        }
        Some(count)
    }

    /// Goes through what waits to be read, and leaves it there.
    pub fn each(&self, f: impl FnMut(&Event)) {
        self.0.0.lock().events.iter().for_each(f);
    }

    /// Whether something waits to be read.
    pub fn ready(&self) -> bool {
        !self.0.0.lock().events.is_empty()
    }

    /// The running thread is woken once something waits to be read.
    pub fn wait(&self) {
        note(&mut self.0.0.lock().waiting);
    }
}

fn note(waiting: &mut Vec<ThreadId>) {
    let me = scheduler::current();
    if !waiting.contains(&me) {
        waiting.push(me);
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let mut all = WATCHES.lock();
        let places = core::mem::take(&mut self.0.0.lock().places);
        for key in places.values() {
            forget(&mut all, key, |watch| Arc::ptr_eq(&watch.inbox, &self.0));
        }
    }
}

impl Inbox {
    fn tell(&self, event: Event) {
        let waiting = {
            let mut told = self.0.lock();
            let last = told.events.back();
            // (The same again, before it's read: once will do, as on Linux.)
            if last.is_some_and(|last| last.what != ENDED && (last.id, last.what, &last.name) == (event.id, event.what, &event.name)) {
                return;
            }
            let event = match told.events.len() < MAX_WAITING {
                true => event,
                false if last.is_some_and(|last| last.what == LOST) => return,
                false => Event { id: -1, what: LOST, pair: 0, name: String::new() },
            };
            told.events.push_back(event);
            core::mem::take(&mut told.waiting)
        };
        waiting.into_iter().for_each(scheduler::wake);
    }
}

/// Takes out the watches at `key` that `which` says.
fn forget(all: &mut Watches, key: &str, which: impl Fn(&Watch) -> bool) {
    let Some(here) = all.get_mut(key) else { return };
    let before = here.len();
    here.retain(|watch| !which(watch));
    COUNT.fetch_sub(before - here.len(), SeqCst);
    if here.is_empty() {
        all.remove(key);
    }
}

/// The same, and tells their watchers.
fn end(all: &mut Watches, key: &str, which: impl Fn(&Watch) -> bool) {
    for watch in all.get(key).into_iter().flatten().filter(|watch| which(watch)) {
        watch.inbox.0.lock().places.remove(&watch.id);
        watch.inbox.tell(Event { id: watch.id, what: ENDED, pair: 0, name: String::new() });
    }
    forget(all, key, which);
}

/// Tells who watches what has the key `key` that `what` was done to it, or
/// to what has the name `name` in it.
fn tell(all: &mut Watches, key: &str, what: u32, pair: u32, name: &str) {
    let Some(here) = all.get(key) else { return };
    let mut once = false;
    for watch in here.iter().filter(|watch| watch.wants & what & ALL != 0) {
        watch.inbox.tell(Event { id: watch.id, what, pair, name: String::from(name) });
        once |= watch.wants & ONCE != 0;
    }
    if once {
        end(all, key, |watch| watch.wants & ONCE != 0 && watch.wants & what & ALL != 0);
    }
}

/// A file or folder, as its watchers know it.
pub struct Place {
    key: String,
    /// The key of the folder it's in, and its name there. (None: a drive's
    /// top folder, or a name of Genesis's own, which no one's told of.)
    parent: Option<(String, String)>,
}

impl Place {
    fn new(key: String, inner: &str) -> Place {
        let name = inner.trim_matches('/').rsplit('/').next().unwrap_or("");
        let ours = name.is_empty() || name.starts_with(super::HIDDEN) || name.eq_ignore_ascii_case(fat::NOTES) || fat::companion_of(name).is_some();
        // (A key ends with the name, in small letters, after a "/": that's
        // part of the key of a drive's top folder, and of no other's.)
        let parent = (!ours && key.len() >= name.len()).then(|| {
            let folder = &key[..key.len() - name.len()];
            let at_top = !folder.trim_end_matches('/').contains('/');
            (String::from(if at_top { folder } else { folder.trim_end_matches('/') }), String::from(name))
        });
        Place { key, parent }
    }

    /// Tells who watches it, or the folder it's in, that `what` was done.
    pub fn tell(&self, what: u32) {
        let mut all = WATCHES.lock();
        if let Some((folder, name)) = &self.parent {
            tell(&mut all, folder, what, 0, name);
        }
        tell(&mut all, &self.key, what, 0, "");
    }

}

/// The file or folder claimed with the number `claim`, for its watchers.
/// None if nothing is watched, or it's not on a drive (or not any more).
pub fn place(claim: Option<u64>) -> Option<Place> {
    if !any() {
        return None;
    }
    of_use(claim?, |u| (!u.key.starts_with('\0')).then(|| Place::new(u.key.clone(), &u.inner)))?
}

/// `what` was done to the file or folder claimed with the number `claim`.
pub fn done(claim: Option<u64>, what: u32) {
    if let Some(place) = place(claim) {
        place.tell(what);
    }
}

/// The attributes of the file or folder at `path` were set, or its time.
pub fn attributes_set(path: &str) {
    if any() && let Ok((mount, inner)) = resolve(path) && let Ok(entry) = mount.volume.stat(&inner) {
        done_on(&mount, &inner, ATTRIBUTES | if entry.is_dir { FOLDER } else { 0 });
    }
}

/// `what` was done to the file or folder at `inner` on `mount`.
pub(super) fn done_on(mount: &Mount, inner: &str, what: u32) {
    if any() {
        Place::new(use_key(mount, inner), inner).tell(what);
    }
}

/// The file at `inner` on `mount` was written whole (and `made`, if it
/// wasn't there).
pub(super) fn written(mount: &Mount, inner: &str, made: bool) {
    if any() {
        let place = Place::new(use_key(mount, inner), inner);
        let made = made.then_some(MADE);
        made.into_iter().chain([OPENED, CHANGED, CLOSED_WRITTEN]).for_each(|what| place.tell(what));
    }
}

/// The file (or `folder`) at `inner` on `mount` was deleted: whoever has it
/// open may go on using it, under another name (then `follow` says so next).
pub(super) fn unlinked(mount: &Mount, inner: &str, folder: bool) {
    if !any() {
        return;
    }
    let place = Place::new(use_key(mount, inner), inner);
    let mut all = WATCHES.lock();
    // (One of a hidden name was told of when it got that.)
    let Some((parent, name)) = &place.parent else { return };
    if !folder {
        tell(&mut all, &place.key, ATTRIBUTES, 0, "");
    }
    tell(&mut all, parent, DELETED | if folder { FOLDER } else { 0 }, 0, name);
}

/// A key no place has, for a file whose name another gets (`follow`), until
/// it's `gone`.
pub(super) fn nameless() -> String {
    format!("\0{}", NEXT_PAIR.fetch_add(1, SeqCst))
}

/// What had the key `key` is no more.
pub(super) fn gone(key: &str) {
    if any() {
        let mut all = WATCHES.lock();
        tell(&mut all, key, SELF_DELETED, 0, "");
        end(&mut all, key, |_| true);
    }
}

/// What was at `from` is at `to` now (`follow` has said so), where there
/// was a file that has the key `replaced` now, if any.
pub(super) fn moved(from: (&Mount, &str), to: (&Mount, &str), replaced: Option<&str>) {
    if !any() {
        return;
    }
    let folder = if to.0.volume.stat(to.1).is_ok_and(|entry| entry.is_dir) { FOLDER } else { 0 };
    let (from, to) = (Place::new(use_key(from.0, from.1), from.1), Place::new(use_key(to.0, to.1), to.1));
    let pair = NEXT_PAIR.fetch_add(1, SeqCst);
    let mut all = WATCHES.lock();
    for (place, what) in [(&from, MOVED_FROM), (&to, MOVED_TO)] {
        if let Some((parent, name)) = &place.parent {
            tell(&mut all, parent, what | folder, pair, name);
        }
    }
    if let Some(replaced) = replaced {
        tell(&mut all, replaced, ATTRIBUTES, 0, "");
    }
    tell(&mut all, &to.key, SELF_MOVED, 0, "");
}

/// What has the key `from`, and (a folder) what's in it, has the key `to`
/// from now on.
pub(super) fn follow(from: &str, to: &str) {
    if !any() || from == to {
        return;
    }
    let mut all = WATCHES.lock();
    let moved: Vec<String> = (all.range::<str, _>((Bound::Included(from), Bound::Unbounded)).map(|(key, _)| key))
        .take_while(|key| key.starts_with(from))
        .filter(|key| past(key, from).is_some())
        .cloned()
        .collect();
    for old in moved {
        let Some(watches) = all.remove(&old) else { continue };
        let new = format!("{to}{}", &old[from.len()..]);
        for watch in &watches {
            watch.inbox.0.lock().places.insert(watch.id, new.clone());
        }
        all.entry(new).or_default().extend(watches);
    }
}

/// The drive `source` was taken out.
pub(super) fn drive_gone(source: &str) {
    if !any() {
        return;
    }
    let mut all = WATCHES.lock();
    let top = format!("{source}/");
    let keys: Vec<String> = all.keys().filter(|key| key.starts_with(&top)).cloned().collect();
    for key in keys {
        for watch in all.get(&key).into_iter().flatten() {
            watch.inbox.tell(Event { id: watch.id, what: UNMOUNTED, pair: 0, name: String::new() });
        }
        end(&mut all, &key, |_| true);
    }
}
