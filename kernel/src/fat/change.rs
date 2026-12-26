//! Changing pieces of a file where they are, so that a big file of which a
//! little changed (a database, after each of its transactions) isn't
//! written whole each time it's saved: all of them are changed, or none,
//! even if the power goes halfway.
//!
//! What's to change is noted first, in a file of its own ([`NOTES`], in the
//! top folder), whole and with a checksum. Once the notes are on the disk
//! for good, the pieces are written into the file, and once those are, the
//! notes are struck out. If the power went in between, the notes are found
//! when the volume is next opened (`finish_changes`), and what they say is
//! done again, from the start. Notes that didn't all reach the disk don't
//! match their checksum: then nothing was written into the file yet.
//!
//! Notes are only good for the file as it was then. So that they're never
//! followed later, when it has changed since, they say where it started,
//! its size and its time, before and after: one that's any other way is
//! left alone.
//!
//! (Another system that reads the drive before Genesis has gone on may find
//! a file of which only some is changed.)

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use super::{ARCHIVE, ENTRY_SIZE, Entry, Result, SECTOR_SIZE, Volume, find_entry, now, put_u16, put_u32, split_parent, u32_at};

/// The file the notes are in, in the volume's top folder. (Not listed, and
/// not a program's to write: `fs` sees to that.)
pub const NOTES: &str = ".genesis-changes";
/// A file is changed in pieces of so many bytes.
pub const PIECE: usize = 4096;
/// The most pieces changed at once: past that a file's written whole.
pub const MOST: usize = 1024;
/// The least the notes' file is made, to be big enough for the next too.
const LEAST_NOTES: usize = 256 * 1024;

const MAGIC: &[u8; 8] = b"GNSCHG01";
/// What the notes start with: the mark, the checksum of all after it, how
/// long the path is and how many pieces there are, the file's size before
/// and after, its first cluster, and its time before and after (FAT's date
/// and time in one). Then the path and the pieces' numbers, and from the
/// next whole sector on, the pieces.
const HEADER: usize = 44;

/// Notes, whole, as they are on the disk.
struct Notes {
    bytes: Vec<u8>,
}

/// The checksum of the notes: of all that's after it. (Against notes that
/// are there in part, not against someone making them up.)
fn sum(bytes: &[u8]) -> u64 {
    let mut sum = 0x9E37_79B9_7F4A_7C15u64;
    for part in bytes.chunks(8) {
        let mut word = [0; 8];
        word[..part.len()].copy_from_slice(part);
        sum = (sum ^ u64::from_le_bytes(word)).wrapping_mul(0xFF51_AFD7_ED55_8CCD).rotate_left(29);
    }
    sum ^ bytes.len() as u64
}

fn stamp(entry: &Entry) -> u32 {
    (entry.modified.0 as u32) << 16 | entry.modified.1 as u32
}

impl Notes {
    /// Notes to make the file at `path`, which `entry` is, `size` long, with
    /// what `read` gives in the pieces with these `numbers`.
    fn make(path: &str, entry: &Entry, size: u32, numbers: &[u32], mut read: impl FnMut(u64, &mut [u8])) -> Notes {
        let start = (HEADER + path.len() + 4 * numbers.len()).next_multiple_of(SECTOR_SIZE);
        let mut bytes = vec![0; start + numbers.len() * PIECE];
        let (date, time) = now();
        bytes[..8].copy_from_slice(MAGIC);
        let said = [path.len() as u32, numbers.len() as u32, entry.size, size, entry.first_cluster, stamp(entry), (date as u32) << 16 | time as u32];
        for (i, value) in said.into_iter().enumerate() {
            put_u32(&mut bytes, 16 + 4 * i, value);
        }
        bytes[HEADER..HEADER + path.len()].copy_from_slice(path.as_bytes());
        for (i, &number) in numbers.iter().enumerate() {
            put_u32(&mut bytes, HEADER + path.len() + 4 * i, number);
            let at = number as u64 * PIECE as u64;
            let len = (size as u64 - at).min(PIECE as u64) as usize;
            read(at, &mut bytes[start + i * PIECE..][..len]);
        }
        let sum = sum(&bytes[16..]);
        bytes[8..16].copy_from_slice(&sum.to_le_bytes());
        Notes { bytes }
    }

    /// The notes in `bytes`, if they're there whole.
    fn read(mut bytes: Vec<u8>) -> Option<Notes> {
        if bytes.len() < HEADER || &bytes[..8] != MAGIC {
            return None;
        }
        let (path, count) = (u32_at(&bytes, 16) as usize, u32_at(&bytes, 20) as usize);
        if path > bytes.len() || count > MOST {
            return None;
        }
        let len = (HEADER + path + 4 * count).next_multiple_of(SECTOR_SIZE) + count * PIECE;
        if len > bytes.len() {
            return None;
        }
        // (The file may be longer than what's noted in it now.)
        bytes.truncate(len);
        if u64::from_le_bytes(bytes[8..16].try_into().unwrap()) != sum(&bytes[16..]) {
            return None;
        }
        let notes = Notes { bytes };
        let within = (0..count).all(|i| (notes.number(i) as u64 * PIECE as u64) < notes.size().1 as u64);
        (within && core::str::from_utf8(notes.path_bytes()).is_ok()).then_some(notes)
    }

    fn path_bytes(&self) -> &[u8] {
        &self.bytes[HEADER..HEADER + u32_at(&self.bytes, 16) as usize]
    }

    fn path(&self) -> &str {
        core::str::from_utf8(self.path_bytes()).unwrap_or("")
    }

    fn count(&self) -> usize {
        u32_at(&self.bytes, 20) as usize
    }

    /// The number of the piece that's noted `i`th.
    fn number(&self, i: usize) -> u32 {
        u32_at(&self.bytes, HEADER + self.path_bytes().len() + 4 * i)
    }

    /// The pieces noted from the `i`th to the `end`th, one after the other.
    fn pieces(&self, i: usize, end: usize) -> &[u8] {
        let start = self.bytes.len() - self.count() * PIECE;
        &self.bytes[start + i * PIECE..start + end * PIECE]
    }

    /// The file's size before and after.
    fn size(&self) -> (u32, u32) {
        (u32_at(&self.bytes, 24), u32_at(&self.bytes, 28))
    }

    /// Its time after.
    fn stamp(&self) -> (u16, u16) {
        let stamp = u32_at(&self.bytes, 40);
        ((stamp >> 16) as u16, stamp as u16)
    }

    /// Whether they're about the file `entry` is: as it was before, or as
    /// it is after.
    fn fit(&self, entry: &Entry) -> bool {
        let is = (entry.size, stamp(entry));
        !entry.is_dir && entry.first_cluster == u32_at(&self.bytes, 32) && (is == (self.size().0, u32_at(&self.bytes, 36)) || is == (self.size().1, u32_at(&self.bytes, 40)))
    }
}

impl Volume {
    /// Makes the file at `path`, which is `old` long, `size` long (no
    /// shorter than it is), with what `read` gives in the pieces with these
    /// `numbers` (in order) and in what's added: the rest is as it was. All
    /// that is on the disk for good once this returns; if the power goes
    /// before, the file is as it was, or as it's to be.
    ///
    /// If it says it failed, what's in the file isn't sure: it's to be
    /// written whole, and `written_whole` told.
    pub fn change(self: &Arc<Volume>, path: &str, (old, size): (u64, u64), numbers: &[u32], read: impl FnMut(u64, &mut [u8])) -> Result<()> {
        let path = path.trim_matches('/');
        // (One at a time: there's one file of notes.)
        let mut failed = self.changing.lock();
        let entry = self.stat(path)?;
        if failed.is_some() || entry.is_dir || entry.first_cluster == 0 || entry.size as u64 != old || size < old || size > u32::MAX as u64 {
            return Err("that file can't be changed where it is");
        }
        // What's added, from the piece the file ends in now.
        let added = if size > old { (old / PIECE as u64) as u32..size.div_ceil(PIECE as u64) as u32 } else { 0..0 };
        let before = numbers.iter().copied().filter(|number| !added.contains(number) && (*number as u64 * PIECE as u64) < old);
        let numbers: Vec<u32> = before.chain(added.clone()).collect();
        if numbers.len() > MOST {
            return Err("too much of that file changed");
        }
        let notes = Notes::make(path, &entry, size as u32, &numbers, read);
        self.note(&notes)?;
        let done = self.apply(&notes).and_then(|()| self.device.flush());
        if done.is_err() {
            // The notes stay, for the next time the volume's opened, and no
            // others take their place, unless it's written whole now.
            *failed = Some(String::from(path));
        } else {
            // (Struck out, in case what they're about is changed by
            // something that knows nothing of them. It needn't be sure.)
            let _ = self.strike_out();
        }
        done
    }

    /// The file at `path` has been written whole, so that if changing it
    /// failed before, that's been made good: the notes of it go.
    pub fn written_whole(self: &Arc<Volume>, path: &str) {
        let mut failed = self.changing.lock();
        if failed.as_deref().is_some_and(|failed| failed.eq_ignore_ascii_case(path.trim_matches('/'))) && self.strike_out().and_then(|()| self.device.flush()).is_ok() {
            *failed = None;
        }
    }

    /// Puts the notes on the disk, for good.
    fn note(self: &Arc<Volume>, notes: &Notes) -> Result<()> {
        if self.stat(NOTES).is_ok_and(|entry| entry.size as usize >= notes.bytes.len()) {
            self.reader(NOTES)?.overwrite(0, &notes.bytes)?;
            return self.device.flush();
        }
        let mut bytes = notes.bytes.clone();
        bytes.resize(bytes.len().max(LEAST_NOTES).next_power_of_two(), 0);
        self.write(NOTES, &bytes)
    }

    fn strike_out(self: &Arc<Volume>) -> Result<()> {
        self.reader(NOTES)?.overwrite(0, &[0; SECTOR_SIZE])
    }

    /// Does what the notes say: again from the start, if some of it's done.
    fn apply(self: &Arc<Volume>, notes: &Notes) -> Result<()> {
        let path = notes.path();
        let (_, size) = notes.size();
        let mut file = self.reader(path)?;
        let there = file.size();
        // Into what the file has already: pieces next to each other at once.
        // (Its last sector whole, the zeros after its end too.)
        let mut i = 0;
        while i < notes.count() {
            let at = notes.number(i) as u64 * PIECE as u64;
            let run = (1..notes.count() - i).take_while(|&k| notes.number(i + k) == notes.number(i) + k as u32).count() + 1;
            if at < there {
                let len = (there.next_multiple_of(SECTOR_SIZE as u64) - at).min((run * PIECE) as u64) as usize;
                file.overwrite(at, &notes.pieces(i, i + run)[..len])?;
            }
            i += run;
        }
        if size as u64 == there {
            return self.set_stamp(path, notes.stamp());
        }
        // On its end.
        let mut writer = self.writer(path, there)?;
        writer.stamp = Some(notes.stamp());
        for i in 0..notes.count() {
            let at = notes.number(i) as u64 * PIECE as u64;
            let (from, to) = (there.max(at) - at, (size as u64 - at).min(PIECE as u64));
            if from < to {
                writer.write(&notes.pieces(i, i + 1)[from as usize..to as usize])?;
            }
        }
        writer.finish()
    }

    /// Notes in the file's entry that it was changed at `stamp`.
    fn set_stamp(&self, path: &str, (date, time): (u16, u16)) -> Result<()> {
        let (parent, name) = split_parent(path);
        let mut state = self.state.lock();
        let dir = self.find_dir(&mut state, parent)?;
        let mut data = self.load_dir(&mut state, dir)?;
        let entry = find_entry(&data, name).ok_or("no such file or folder")?;
        let short = entry.slots.end - ENTRY_SIZE;
        let slot = &mut data.bytes[short..entry.slots.end];
        slot[11] |= ARCHIVE;
        put_u16(slot, 18, date);
        put_u16(slot, 22, time);
        put_u16(slot, 24, date);
        self.save_dir(&mut state, &data, short..entry.slots.end)
    }

    /// Goes on with a change the power went in the middle of, if one did:
    /// for a volume just opened, before anything else is done with it. The
    /// file it changed, if so.
    pub fn finish_changes(self: &Arc<Volume>) -> Result<Option<String>> {
        let Ok(entry) = self.stat(NOTES) else { return Ok(None) };
        let mut changed = None;
        if !entry.is_dir && entry.size as usize <= (MOST + 1) * PIECE * 2 {
            let mut bytes = vec![0; entry.size as usize];
            let mut done = 0;
            let mut file = self.reader(NOTES)?;
            // (Unreadable, they never were whole on the disk.)
            while done < bytes.len() {
                match file.read_at(done as u64, &mut bytes[done..]) {
                    Ok(count) if count > 0 => done += count,
                    _ => break,
                }
            }
            if done == bytes.len()
                && let Some(notes) = Notes::read(bytes)
                && self.stat(notes.path()).is_ok_and(|entry| notes.fit(&entry))
            {
                self.apply(&notes)?;
                self.device.flush()?;
                changed = Some(String::from(notes.path()));
            }
        }
        self.remove(NOTES)?;
        self.device.flush()?;
        Ok(changed)
    }
}
