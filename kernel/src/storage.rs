//! The disks the kernel found, and the partitions on them.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::block::{BlockDevice, Counted, SECTOR_SIZE, Slice};
use crate::sync::Mutex;
use crate::{ahci, fat, nvme, pci};

const MBR_SIGNATURE: [u8; 2] = [0x55, 0xAA];
const MBR_ENTRIES: usize = 446;
const GPT_PROTECTIVE: u8 = 0xEE;
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";
const MAX_GPT_ENTRIES: u64 = 128;

pub struct Disk {
    /// "sata0", "sata1", ...
    pub name: String,
    pub model: String,
    pub device: Arc<dyn BlockDevice>,
}

/// A place a filesystem can live: a partition, or a whole disk without a
/// partition table.
pub struct Volume {
    /// "sata0p1" for a partition, "sata1" for a whole disk.
    pub name: String,
    pub device: Arc<dyn BlockDevice>,
}

static DISKS: Mutex<Vec<Arc<Disk>>> = Mutex::new(Vec::new());

/// Sets up the disk controllers among `devices` and the disks on them.
pub fn init(devices: &[pci::Device]) {
    let mut disks = Vec::new();
    for controller in devices {
        if (controller.class, controller.subclass, controller.interface) != (0x01, 0x06, 0x01) {
            continue; // not an AHCI controller
        }
        for disk in ahci::init(controller) {
            let name = format!("sata{}", disks.len());
            let model = disk.model.clone();
            disks.push(Arc::new(Disk { name, model, device: Arc::new(Counted::new(disk)) }));
        }
    }
    for (i, drive) in nvme::init_all(devices).into_iter().enumerate() {
        let model = drive.model.clone();
        disks.push(Arc::new(Disk { name: format!("nvme{i}"), model, device: Arc::new(Counted::new(drive)) }));
    }
    *DISKS.lock() = disks;
}

pub fn disks() -> Vec<Arc<Disk>> {
    DISKS.lock().clone()
}

/// Adds a disk found after startup (a USB drive), named `stem` and the
/// first free number ("usb0", "usb1", ...).
pub fn add_disk(stem: &str, model: String, device: Arc<dyn BlockDevice>) -> Arc<Disk> {
    let mut disks = DISKS.lock();
    let name = (0..).map(|n| format!("{stem}{n}")).find(|name| !disks.iter().any(|d| &d.name == name)).unwrap();
    let disk = Arc::new(Disk { name, model, device: Arc::new(Counted::new(device)) });
    disks.push(disk.clone());
    disk
}

/// Forgets a disk that's gone (unplugged).
pub fn remove_disk(name: &str) {
    DISKS.lock().retain(|d| d.name != name);
}

/// Makes sure everything written to the disks is stored permanently, not
/// just in their caches: before the power goes. Whether all of them could.
pub fn flush_all() -> bool {
    disks().iter().fold(true, |all, disk| disk.device.flush().is_ok() && all)
}

/// The volumes on `disk`.
pub fn volumes(disk: &Disk) -> Vec<Volume> {
    match partitions(&disk.device) {
        Some(partitions) => partitions
            .into_iter()
            .enumerate()
            .map(|(i, (start, sectors))| Volume {
                name: format!("{}p{}", disk.name, i + 1),
                device: Arc::new(Slice::new(disk.device.clone(), start, sectors)),
            })
            .collect(),
        None => Vec::from([Volume { name: disk.name.clone(), device: disk.device.clone() }]),
    }
}

fn read_sector(device: &Arc<dyn BlockDevice>, lba: u64) -> Option<[u8; SECTOR_SIZE]> {
    let mut sector = [0; SECTOR_SIZE];
    device.read(lba, &mut sector).ok()?;
    Some(sector)
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

/// The (first sector, sector count) of each partition, or `None` if the
/// disk has no partition table.
fn partitions(device: &Arc<dyn BlockDevice>) -> Option<Vec<(u64, u64)>> {
    let first = read_sector(device, 0)?;
    // A filesystem straight on the disk also ends its first sector with the
    // MBR signature, so check for that first.
    if first[510..512] != MBR_SIGNATURE || fat::looks_like_fat(&first) {
        return None;
    }
    let entries: Vec<&[u8]> = (0..4).map(|i| &first[MBR_ENTRIES + 16 * i..][..16]).collect();
    if entries.iter().any(|e| e[4] == GPT_PROTECTIVE) {
        return gpt_partitions(device);
    }
    // MBR: type at byte 4, then the first sector and size as 32-bit numbers.
    Some(entries.iter().filter(|e| e[4] != 0).map(|e| (u32_at(e, 8) as u64, u32_at(e, 12) as u64)).collect())
}

/// Reads a GUID Partition Table, the modern kind.
fn gpt_partitions(device: &Arc<dyn BlockDevice>) -> Option<Vec<(u64, u64)>> {
    let header = read_sector(device, 1)?;
    if &header[..8] != GPT_SIGNATURE {
        return None;
    }
    let table = u64_at(&header, 72);
    let count = (u32_at(&header, 80) as u64).min(MAX_GPT_ENTRIES);
    let entry_size = u32_at(&header, 84) as u64;
    // Entries are 128 bytes everywhere in practice; anything else is a
    // crafted disk (a huge size would want gigabytes to read the table).
    if entry_size != 128 {
        return None;
    }
    let disk_sectors = device.sectors();
    let mut bytes = alloc::vec![0; (count * entry_size).div_ceil(SECTOR_SIZE as u64) as usize * SECTOR_SIZE];
    device.read(table, &mut bytes).ok()?;
    let partitions = bytes
        .chunks(entry_size as usize)
        .take(count as usize)
        .filter(|entry| entry[..16].iter().any(|&b| b != 0)) // an unused entry has a zero type
        .map(|entry| (u64_at(entry, 32), u64_at(entry, 40)))
        // Only partitions that are really on the disk.
        .filter(|&(first, last)| first <= last && last < disk_sectors)
        .map(|(first, last)| (first, last - first + 1))
        .collect();
    Some(partitions)
}

/// Whether the volume's first sector is all zeros, so formatting it can't
/// destroy anything.
pub fn is_blank(volume: &Volume) -> bool {
    read_sector(&volume.device, 0).is_some_and(|sector| sector.iter().all(|&b| b == 0))
}
