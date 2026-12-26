//! A drive in memory for these checks, which fails or loses its power when
//! it's told to.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::block::{self, BlockDevice, SECTOR_SIZE};
use crate::fat::Volume;

pub type Sectors = BTreeMap<u64, [u8; SECTOR_SIZE]>;

#[derive(Clone, Copy, PartialEq)]
pub enum Fault {
    None,
    /// This write fails, or this one and all after it.
    Once(usize),
    From(usize),
}

/// A drive in memory: what's on it, and the writes since it was made, with
/// how many of them each `flush` made sure of.
pub struct Drive {
    sectors: u64,
    pub state: Mutex<State>,
}

pub struct State {
    start: Arc<Sectors>,
    now: Sectors,
    pub writes: Vec<(u64, [u8; SECTOR_SIZE])>,
    /// Before which writes there was a flush.
    pub flushes: Vec<usize>,
    pub asked: usize,
    pub fault: Fault,
}

impl Drive {
    pub fn new(sectors: u64, start: Arc<Sectors>, fault: Fault) -> Arc<Drive> {
        let state = State { start, now: Sectors::new(), writes: Vec::new(), flushes: Vec::new(), asked: 0, fault };
        Arc::new(Drive { sectors, state: Mutex::new(state) })
    }

    /// Everything on it now.
    pub fn contents(&self) -> Sectors {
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

pub const SECTORS: u64 = 70_000;

pub fn mount(drive: &Arc<Drive>) -> Arc<Volume> {
    Arc::new(Volume::mount(drive.clone()).expect("the drive can be opened"))
}

pub fn read(volume: &Arc<Volume>, path: &str) -> Option<Vec<u8>> {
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
