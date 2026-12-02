//! Block devices: anything that stores data in 512-byte sectors, such as a
//! disk or one partition of it.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub const SECTOR_SIZE: usize = 512;

pub type Result<T> = core::result::Result<T, &'static str>;

pub trait BlockDevice: Send + Sync {
    fn sectors(&self) -> u64;
    /// Reads whole sectors starting at sector `lba`; `buffer` must be a
    /// multiple of 512 bytes long.
    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<()>;
    /// Writes whole sectors starting at sector `lba`.
    fn write(&self, lba: u64, buffer: &[u8]) -> Result<()>;
    /// Makes sure everything written so far is stored permanently.
    fn flush(&self) -> Result<()>;
}

/// Checks a transfer of `buffer_len` bytes at sector `lba` fits on a device
/// with `sectors` sectors.
pub fn check_range(lba: u64, buffer_len: usize, sectors: u64) -> Result<()> {
    if buffer_len % SECTOR_SIZE != 0 {
        return Err("transfers must be whole sectors");
    }
    match lba.checked_add((buffer_len / SECTOR_SIZE) as u64) {
        Some(end) if end <= sectors => Ok(()),
        _ => Err("past the end of the disk"),
    }
}

/// Part of another device, such as a partition.
pub struct Slice {
    device: Arc<dyn BlockDevice>,
    start: u64,
    sectors: u64,
}

impl Slice {
    pub fn new(device: Arc<dyn BlockDevice>, start: u64, sectors: u64) -> Slice {
        Slice { device, start, sectors }
    }
}

impl BlockDevice for Slice {
    fn sectors(&self) -> u64 {
        self.sectors
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<()> {
        check_range(lba, buffer.len(), self.sectors)?;
        self.device.read(self.start + lba, buffer)
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<()> {
        check_range(lba, buffer.len(), self.sectors)?;
        self.device.write(self.start + lba, buffer)
    }

    fn flush(&self) -> Result<()> {
        self.device.flush()
    }
}

/// Bytes read from and written to every disk since startup.
pub static READ_BYTES: AtomicU64 = AtomicU64::new(0);
pub static WRITTEN_BYTES: AtomicU64 = AtomicU64::new(0);

/// A whole disk, counting what's read from and written to it (for Task
/// Manager) into `READ_BYTES` and `WRITTEN_BYTES`.
pub struct Counted(pub Arc<dyn BlockDevice>);

impl BlockDevice for Counted {
    fn sectors(&self) -> u64 {
        self.0.sectors()
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<()> {
        self.0.read(lba, buffer)?;
        READ_BYTES.fetch_add(buffer.len() as u64, Relaxed);
        Ok(())
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<()> {
        self.0.write(lba, buffer)?;
        WRITTEN_BYTES.fetch_add(buffer.len() as u64, Relaxed);
        Ok(())
    }

    fn flush(&self) -> Result<()> {
        self.0.flush()
    }
}
