//! Reading and writing a file a piece at a time, so a file can be bigger
//! than memory and opening one costs only what's read of it.
//!
//! A [`Reader`] finds the file's clusters as reading reaches them, keeping
//! them as runs of neighbouring clusters (a file Genesis wrote is usually
//! one run), and reads straight into the caller's buffer.
//!
//! A [`Writer`] writes into fresh clusters, linked among themselves only,
//! while the file's entry still points at its old contents. Closing it
//! (`finish`) joins them on, points the entry at them, and frees the old
//! clusters they replace, each step on the disk for good before the next: so
//! if the computer stops halfway, or its power goes, the file is as it was
//! before or as it is after, never some of both (with some clusters lost
//! until the disk is checked). `tests/fat-rename` tries that (`fat-save`).

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use super::{ARCHIVE, ENTRY_SIZE, Entry, MAX_STARTS, Result, SECTOR_SIZE, START, Start, Volume, find_entry, now, put_u16, put_u32, set_entry_cluster, split_parent};

/// Full clusters waiting in a writer are written once there are this many
/// bytes of them.
const WRITE_BATCH: usize = 1 << 20;
const SHORT: &str = "the filesystem is damaged (a file is shorter than it says)";
/// FAT keeps a file's size in 32 bits.
const LARGEST_FILE: u64 = u32::MAX as u64;

/// A file being read a piece at a time.
pub struct Reader {
    volume: Arc<Volume>,
    size: u64,
    /// The clusters found so far: runs of (index in the file, first
    /// cluster, how many in a row).
    runs: Vec<(u32, u32, u32)>,
    /// How many of the file's clusters are found, and the last of them.
    found: u32,
    last: u32,
    first: u32,
    /// What it starts with, if that was kept, or has been read since.
    start: Option<Start>,
    /// The volume's count of changes when the file was found.
    seen: u64,
}

impl Reader {
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether all of it is at hand, without reading the disk.
    pub fn is_at_hand(&self) -> bool {
        self.size == 0 || self.size <= START as u64 && self.start.is_some()
    }

    /// What the file starts with (see `Start`): read from the disk only if
    /// nobody has lately.
    fn start(&mut self) -> Result<Start> {
        if let Some(start) = self.start {
            return Ok(start);
        }
        if !self.volume.is_valid_cluster(self.first) {
            return Err(SHORT);
        }
        let mut sector = [0; SECTOR_SIZE];
        self.volume.device.read(self.volume.cluster_sector(self.first), &mut sector)?;
        let mut start = [0; START];
        start.copy_from_slice(&sector[..START]);
        let mut state = self.volume.state.lock();
        // (Else the cluster may be another file's by now, or the file may
        // have been changed as this read it.)
        if state.changes == self.seen {
            if state.starts.len() >= MAX_STARTS {
                state.starts.clear();
            }
            state.starts.insert(self.first, start);
        }
        self.start = Some(start);
        Ok(start)
    }

    /// Reads from `offset` into `buffer`; returns how many bytes it read
    /// (0 at the end of the file).
    pub fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        if offset >= self.size || buffer.is_empty() {
            return Ok(0);
        }
        let len = (buffer.len() as u64).min(self.size - offset) as usize;
        if offset as usize + len <= START {
            buffer[..len].copy_from_slice(&self.start()?[offset as usize..offset as usize + len]);
            return Ok(len);
        }
        let cluster_bytes = self.volume.cluster_bytes() as u64;
        let last_index = ((offset + len as u64 - 1) / cluster_bytes) as u32;
        self.find_up_to(last_index)?;
        let mut done = 0;
        while done < len {
            let at = offset + done as u64;
            let index = (at / cluster_bytes) as u32;
            let within = (at % cluster_bytes) as usize;
            let (cluster, in_row) = self.cluster(index);
            if within == 0 && len - done >= cluster_bytes as usize {
                // Whole clusters, as many in a row as wanted: straight in.
                let count = in_row.min(((len - done) / cluster_bytes as usize) as u32);
                let bytes = count as usize * cluster_bytes as usize;
                self.volume.device.read(self.volume.cluster_sector(cluster), &mut buffer[done..done + bytes])?;
                done += bytes;
            } else {
                // Part of a cluster: the sectors it's in, then the part.
                let wanted = (cluster_bytes as usize - within).min(len - done);
                let first_sector = within / SECTOR_SIZE;
                let sectors = (within + wanted).div_ceil(SECTOR_SIZE) - first_sector;
                let mut bounce = vec![0; sectors * SECTOR_SIZE];
                self.volume.device.read(self.volume.cluster_sector(cluster) + first_sector as u64, &mut bounce)?;
                let from = within - first_sector * SECTOR_SIZE;
                buffer[done..done + wanted].copy_from_slice(&bounce[from..from + wanted]);
                done += wanted;
            }
        }
        Ok(len)
    }

    /// Writes `data`, whole sectors, over what's in the file from `offset`
    /// on, where a sector starts: up to the end of its last one, at most.
    pub(super) fn overwrite(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let done = self.overwrite_now(offset, data);
        // (Some of it may be written if it failed.)
        self.start = None;
        Volume::forget_start(&mut self.volume.state.lock(), self.first);
        done
    }

    fn overwrite_now(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let cluster_bytes = self.volume.cluster_bytes();
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let (index, within) = ((at / cluster_bytes as u64) as u32, (at % cluster_bytes as u64) as usize);
            self.find_up_to(((offset + data.len() as u64 - 1) / cluster_bytes as u64) as u32)?;
            let (cluster, in_row) = self.cluster(index);
            let count = (in_row as usize * cluster_bytes - within).min(data.len() - done);
            self.volume.device.write(self.volume.cluster_sector(cluster) + (within / SECTOR_SIZE) as u64, &data[done..done + count])?;
            done += count;
        }
        Ok(())
    }

    /// The cluster at `index` in the file (found already), and how many
    /// follow it in a row, itself included.
    fn cluster(&self, index: u32) -> (u32, u32) {
        let run = self.runs.partition_point(|&(start, _, _)| start <= index) - 1;
        let (start, cluster, count) = self.runs[run];
        (cluster + (index - start), count - (index - start))
    }

    /// Follows the chain until cluster `index` of the file is known.
    fn find_up_to(&mut self, index: u32) -> Result<()> {
        if index < self.found {
            return Ok(());
        }
        let needed = self.size.div_ceil(self.volume.cluster_bytes() as u64) as u32;
        let mut state = self.volume.state.lock();
        while self.found <= index {
            let next = if self.found == 0 { self.first } else { self.volume.next_cluster(&mut state, self.last)? };
            if !self.volume.is_valid_cluster(next) || self.found >= needed {
                return Err(SHORT);
            }
            match self.runs.last_mut() {
                Some((_, start, count)) if *start + *count == next => *count += 1,
                _ => self.runs.push((self.found, next, 1)),
            }
            self.found += 1;
            self.last = next;
        }
        Ok(())
    }
}

/// A file being written a piece at a time; see the module's notes.
pub struct Writer {
    volume: Arc<Volume>,
    /// The file, inside the volume.
    path: String,
    /// The old file's clusters that stay (appending): how many, and the
    /// last of them.
    kept: u32,
    kept_last: u32,
    /// The old file's first cluster.
    old_first: u32,
    /// The new clusters written so far, as runs (first, how many).
    new: Vec<(u32, u32)>,
    /// Bytes not written to the disk yet: whole clusters, then a part.
    pending: Vec<u8>,
    /// The file's size so far.
    size: u64,
    /// When it's to say it was changed, if not when it's finished.
    pub(super) stamp: Option<(u16, u16)>,
    finished: bool,
}

impl Volume {
    /// Opens the file at `path` to read a piece at a time.
    pub fn reader(self: &Arc<Volume>, path: &str) -> Result<Reader> {
        self.open(path)?.1.ok_or("that's a folder")
    }

    /// Finds the file or folder at `path`, and opens it to read, if it's a
    /// file.
    pub fn open(self: &Arc<Volume>, path: &str) -> Result<(Entry, Option<Reader>)> {
        let mut state = self.state.lock();
        let entry = self.find(&mut state, path)?;
        let reader = (!entry.is_dir).then(|| Reader {
            volume: self.clone(),
            size: entry.size as u64,
            runs: Vec::new(),
            found: 0,
            last: 0,
            first: entry.first_cluster,
            start: state.starts.get(&entry.first_cluster).copied(),
            seen: state.changes,
        });
        Ok((entry, reader))
    }

    /// Starts writing the file at `path`, which must exist: the first
    /// `keep` bytes of what's in it now stay (0 to replace it all, its size
    /// to add to its end). Nothing changes on the disk for anyone reading
    /// it until [`Writer::finish`].
    pub fn writer(self: &Arc<Volume>, path: &str, keep: u64) -> Result<Writer> {
        let entry = self.stat(path)?;
        if entry.is_dir {
            return Err("that's a folder");
        }
        let keep = keep.min(entry.size as u64);
        let cluster_bytes = self.cluster_bytes() as u64;
        let kept = (keep / cluster_bytes) as u32;
        let partial = (keep % cluster_bytes) as usize;
        let mut writer = Writer {
            volume: self.clone(),
            path: String::from(path),
            kept,
            kept_last: 0,
            old_first: entry.first_cluster,
            new: Vec::new(),
            pending: Vec::new(),
            size: keep,
            stamp: None,
            finished: false,
        };
        if kept > 0 || partial > 0 {
            let mut state = self.state.lock();
            let chain = self.chain_start(&mut state, entry.first_cluster, kept as usize + (partial > 0) as usize)?;
            drop(state);
            if chain.len() < kept as usize + (partial > 0) as usize {
                return Err(SHORT);
            }
            if kept > 0 {
                writer.kept_last = chain[kept as usize - 1];
            }
            // The part of a cluster that stays is written again, into a new
            // cluster, so the old one is untouched until the end.
            if partial > 0 {
                let mut cluster = vec![0; self.cluster_bytes()];
                self.read_clusters(&chain[kept as usize..], &mut cluster)?;
                cluster.truncate(partial);
                writer.pending = cluster;
            }
        }
        Ok(writer)
    }
}

impl Writer {
    /// The file has been moved to `path` on its volume: it's found there
    /// when it's finished.
    pub fn moved(&mut self, path: &str) {
        self.path = String::from(path);
    }

    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        if self.size + data.len() as u64 > LARGEST_FILE {
            return Err("FAT files can't be over 4 GiB");
        }
        self.pending.extend_from_slice(data);
        self.size += data.len() as u64;
        if self.pending.len() >= WRITE_BATCH {
            let whole = self.pending.len() / self.volume.cluster_bytes() * self.volume.cluster_bytes();
            self.write_out(whole)?;
        }
        Ok(())
    }

    /// Writes the first `bytes` of `pending` (whole clusters, but for the
    /// file's last) into new clusters, linked onto the new ones before.
    fn write_out(&mut self, bytes: usize) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let volume = self.volume.clone();
        let count = bytes.div_ceil(volume.cluster_bytes());
        let chain = {
            let mut state = volume.state.lock();
            let chain = volume.allocate_chain(&mut state, count)?;
            if let Some(&(start, len)) = self.new.last() {
                volume.set_next_cluster(&mut state, start + len - 1, chain[0])?;
                volume.flush_fat(&mut state)?;
            }
            chain
        };
        for &cluster in &chain {
            match self.new.last_mut() {
                Some((start, len)) if *start + *len == cluster => *len += 1,
                _ => self.new.push((cluster, 1)),
            }
        }
        volume.write_clusters(&chain, &self.pending[..bytes])?;
        self.pending.drain(..bytes);
        Ok(())
    }

    /// Writes what's left, then makes the new contents the file's: they're on
    /// the disk for good once this returns.
    pub fn finish(mut self) -> Result<()> {
        let result = self.finish_inner();
        if result.is_ok() {
            self.finished = true;
        }
        result
    }

    fn finish_inner(&mut self) -> Result<()> {
        let rest = self.pending.len();
        self.write_out(rest)?;
        let volume = self.volume.clone();
        // (Before others are kept waiting: this may take a moment.)
        if !self.new.is_empty() {
            volume.device.flush()?;
        }
        let mut state = volume.state.lock();
        let (parent, name) = split_parent(&self.path);
        let dir = volume.find_dir(&mut state, parent)?;
        let mut data = volume.load_dir(&mut state, dir)?;
        let entry = find_entry(&data, name).ok_or("the file was moved or deleted while it was being written")?;
        let new_first = self.new.first().map_or(0, |&(start, _)| start);
        // The old clusters from the first one replaced on: freed at the end.
        let old_tail = if self.kept == 0 { self.old_first } else { volume.next_cluster(&mut state, self.kept_last)? };
        // (The first of the new ones starts with what the last of the old
        // ones held: joined on, the file is as it was still.)
        let next = if new_first != 0 { new_first } else { volume.end_of_chain() };
        let joined = match self.kept {
            0 => Ok(()),
            _ => volume.set_next_cluster(&mut state, self.kept_last, next).and_then(|()| volume.flush_fat(&mut state)).and_then(|()| volume.device.flush()),
        };
        let slot = &mut data.bytes[entry.slots.end - ENTRY_SIZE..entry.slots.end];
        if self.kept == 0 {
            set_entry_cluster(slot, new_first);
        }
        put_u32(slot, 28, self.size as u32);
        slot[11] |= ARCHIVE;
        let (date, time) = self.stamp.unwrap_or_else(now);
        put_u16(slot, 18, date);
        put_u16(slot, 22, time);
        put_u16(slot, 24, date);
        if let Err(problem) = joined.and_then(|()| volume.save_dir(&mut state, &data, entry.slots.end - ENTRY_SIZE..entry.slots.end)) {
            // The old file goes on as it was, if the disk lets it.
            if self.kept > 0 {
                let back = if volume.is_valid_cluster(old_tail) { old_tail } else { volume.end_of_chain() };
                let _ = volume.set_next_cluster(&mut state, self.kept_last, back).and_then(|()| volume.flush_fat(&mut state));
            }
            return Err(problem);
        }
        // The new clusters are the file's now: nothing to free if this fails.
        self.new.clear();
        volume.device.flush()?;
        if volume.is_valid_cluster(old_tail) {
            let old = volume.chain(&mut state, old_tail)?;
            volume.free_clusters(&mut state, &old)?;
        }
        Ok(())
    }
}

impl Drop for Writer {
    /// A writer dropped without finishing gives its new clusters back; the
    /// file stays as it was.
    fn drop(&mut self) {
        if self.finished || self.new.is_empty() {
            return;
        }
        let clusters: Vec<u32> = self.new.iter().flat_map(|&(start, len)| start..start + len).collect();
        let mut state = self.volume.state.lock();
        let _ = self.volume.free_clusters(&mut state, &clusters);
    }
}
