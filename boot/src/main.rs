//! Genesis OS bootloader.
//!
//! The PC firmware (UEFI) runs this first. It loads the kernel from
//! `\genesis\kernel.elf` and any programs from `\genesis\programs\`, builds
//! the kernel's page tables, writes down what the kernel needs to know in a
//! `BootInfo`, then leaves the firmware behind and jumps into the kernel.
//!
//! Those files are normally on the drive this bootloader was started from.
//! Started from somewhere else, such as Ventoy's menu on a pendrive (from a
//! partition the firmware may not even be able to read), it looks for them
//! on every drive the firmware can read, preferring one named GENESIS.
//!
//! Signed for Secure Boot, it checks the kernel and the programs against
//! a list of their hashes signed with the same key before running them
//! (see `verify`): with Secure Boot on, anything that doesn't match stops
//! it (or, for a program, leaves that program out).

#![no_std]
#![no_main]

extern crate alloc;

mod verify;

use core::arch::asm;
use core::convert::Infallible;
use core::mem::size_of;
use core::ops::Range;
use core::ptr::NonNull;
use core::time::Duration;

use common::boot_info::{
    BOOT_INFO_MAGIC, BootInfo, FileCheck, Framebuffer, MAX_MEMORY_REGIONS, MAX_MODULES, MODULE_NAME_LEN, MemoryKind, MemoryRegion, PixelOrder,
};
use common::elf::{Elf, PF_EXECUTE, PF_WRITE};
use common::layout::{BOOT_STACK_SIZE, DIRECT_MAP, KERNEL_STACKS, PAGE_SIZE};
use common::paging::{self, FrameSource, HUGE_PAGE_SIZE, NO_EXECUTE, WRITABLE};
use uefi::boot::{self, AllocateType, MemoryType, ScopedProtocol, SearchType};
use uefi::mem::memory_map::MemoryMap;
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::file::{Directory, File, FileAttribute, FileMode, FileSystemVolumeLabel, RegularFile};
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::table::cfg::ConfigTableEntry;
use uefi::{CStr16, Status, cstr16, entry, println};

/// For shim (Secure Boot): what this bootloader is, as SBAT ("Secure Boot
/// Advanced Targeting") metadata, so that a version found to be flawed can
/// be revoked by its generation number without revoking the signing key.
/// Shim requires it of programs it loads itself.
#[used]
#[unsafe(link_section = ".sbat")]
static SBAT: [u8; 116] = *b"sbat,1,SBAT Version,sbat,1,https://github.com/rhboot/shim/blob/main/SBAT.md\ngenesis,1,Genesis OS,genesis-boot,0.3,-\n";

/// The screen size to aim for unless `\genesis\display.txt` says otherwise:
/// a typical laptop or desktop screen. The largest mode up to this is used.
const DEFAULT_RESOLUTION: (usize, usize) = (1920, 1080);

/// Everything below 4 GiB goes in the direct map even where the memory map
/// is silent: that's where PCs put devices such as the interrupt controllers.
const LOW_4GIB: u64 = 4 << 30;

const OUT_OF_MEMORY: &str = "out of memory";

type BootResult<T> = Result<T, &'static str>;

#[entry]
fn main() -> Status {
    match boot() {
        Ok(never) => match never {},
        Err(message) => {
            println!("Genesis bootloader: {message}");
            boot::stall(Duration::from_secs(10));
            Status::LOAD_ERROR
        }
    }
}

fn boot() -> BootResult<Infallible> {
    let (fs, mut root) = open_genesis_drive()?;
    // Genesis's files are checked against their signed list before they're
    // run; with Secure Boot on, anything wrong stops here.
    let secure_boot = verify::secure_boot_on();
    let text = read_file(&mut root, cstr16!("\\genesis\\manifest.txt"));
    let signature = read_file(&mut root, cstr16!("\\genesis\\manifest.sig"));
    let mut matched = true;
    let manifest = match verify::Manifest::read(text.as_deref(), signature.as_deref()) {
        Ok(manifest) => manifest,
        Err(problem) => {
            refuse_or_warn(secure_boot, problem)?;
            matched = false;
            None
        }
    };
    let framebuffer = take_framebuffer(wanted_resolution(&mut root)).map_err(|_| "no usable screen")?;
    let kernel_file = read_file(&mut root, cstr16!("\\genesis\\kernel.elf")).ok_or("can't read \\genesis\\kernel.elf")?;
    if let Some(manifest) = &manifest
        && !manifest.matches("kernel.elf", kernel_file)
    {
        refuse_or_warn(secure_boot, "the kernel isn't the one Genesis's key signed")?;
        matched = false;
    }

    // Zero-filled, which is a valid (empty) BootInfo.
    let boot_info = allocate_pages(size_of::<BootInfo>() as u64).ok_or(OUT_OF_MEMORY)?;
    let boot_info = unsafe { &mut *(boot_info as *mut BootInfo) };
    boot_info.magic = BOOT_INFO_MAGIC;
    boot_info.framebuffer = framebuffer;
    boot_info.rsdp = find_rsdp();
    load_programs(&mut root, boot_info, manifest.as_ref(), secure_boot, &mut matched);
    boot_info.secure_boot = secure_boot;
    boot_info.files = match (&manifest, matched) {
        (_, false) => FileCheck::Mismatched,
        (Some(_), true) => FileCheck::Matched,
        (None, true) => FileCheck::Unchecked,
    };

    let no_execute = if paging::enable_no_execute() { NO_EXECUTE } else { 0 };
    let data = WRITABLE | no_execute;
    let frames = &mut UefiFrames;
    let tables = frames.allocate_zeroed().ok_or(OUT_OF_MEMORY)?;
    let entry = load_kernel(frames, tables, kernel_file, no_execute)?;
    unsafe { boot::free_pages(NonNull::from(&mut *kernel_file).cast(), pages(kernel_file.len() as u64)) }
        .map_err(|_| "can't free the kernel file")?;

    // All physical memory, at DIRECT_MAP + its physical address.
    let memory_map = boot::memory_map(MemoryType::LOADER_DATA).map_err(|_| "can't read the memory map")?;
    let memory_end = memory_map
        .entries()
        .map(|entry| entry.phys_start + entry.page_count * PAGE_SIZE)
        .fold(LOW_4GIB, u64::max)
        .next_multiple_of(HUGE_PAGE_SIZE);
    drop(memory_map);
    paging::map_range(frames, tables, DIRECT_MAP, 0..memory_end, data).ok_or(OUT_OF_MEMORY)?;
    // The framebuffer often sits above the end of RAM.
    let fb_start = (framebuffer.phys_base / PAGE_SIZE * PAGE_SIZE).max(memory_end);
    let fb_end = (framebuffer.phys_base + (framebuffer.stride * framebuffer.height * 4) as u64).next_multiple_of(PAGE_SIZE);
    if fb_start < fb_end {
        paging::map_range(frames, tables, DIRECT_MAP + fb_start, fb_start..fb_end, data).ok_or(OUT_OF_MEMORY)?;
    }

    // The kernel's first stack, above an unmapped guard page.
    let stack_bottom = KERNEL_STACKS + PAGE_SIZE;
    let stack = allocate_pages(BOOT_STACK_SIZE).ok_or(OUT_OF_MEMORY)?;
    paging::map_range(frames, tables, stack_bottom, stack..stack + BOOT_STACK_SIZE, data).ok_or(OUT_OF_MEMORY)?;

    // This bootloader, where the firmware put it, so that it keeps running
    // after switching page tables. The kernel removes this mapping.
    let image = own_image()?;
    paging::map_range(frames, tables, image.start, image, 0).ok_or(OUT_OF_MEMORY)?;

    // Firmware objects must be closed while the firmware is still around.
    drop(root);
    drop(fs);
    // SAFETY: nothing obtained from boot services is used after this call.
    let memory_map = unsafe { boot::exit_boot_services(None) };
    record_memory(&memory_map, boot_info);

    let boot_info = DIRECT_MAP + boot_info as *mut BootInfo as u64;
    unsafe { enter_kernel(tables, stack_bottom + BOOT_STACK_SIZE, entry, boot_info) }
}

/// Opens the drive Genesis's files are on: the one this bootloader came
/// from, or else the first drive the firmware can read that has
/// `\genesis\kernel.elf`, one named GENESIS first.
fn open_genesis_drive() -> BootResult<(ScopedProtocol<SimpleFileSystem>, Directory)> {
    if let Ok(mut fs) = boot::get_image_file_system(boot::image_handle())
        && let Ok(mut root) = fs.open_volume()
        && has_kernel(&mut root)
    {
        return Ok((fs, root));
    }
    // To start quickly, firmware often only sets up the drive it started
    // from: have it set up every drive, so their files can be read.
    if let Ok(all) = boot::locate_handle_buffer(SearchType::AllHandles) {
        for &handle in all.iter() {
            let _ = boot::connect_controller(handle, &[], None, true);
        }
    }
    let handles = boot::locate_handle_buffer(SearchType::from_proto::<SimpleFileSystem>())
        .map_err(|_| "can't find a drive with \\genesis\\kernel.elf")?;
    let mut first = None;
    for &handle in handles.iter() {
        let Ok(mut fs) = boot::open_protocol_exclusive::<SimpleFileSystem>(handle) else { continue };
        let Ok(mut root) = fs.open_volume() else { continue };
        if !has_kernel(&mut root) {
            continue;
        }
        if named_genesis(&mut root) {
            return Ok((fs, root));
        }
        first.get_or_insert((fs, root));
    }
    first.ok_or("can't find a drive with \\genesis\\kernel.elf")
}

fn has_kernel(root: &mut Directory) -> bool {
    root.open(cstr16!("\\genesis\\kernel.elf"), FileMode::Read, FileAttribute::empty()).is_ok()
}

/// Whether the drive is named (labelled) GENESIS, in any case.
fn named_genesis(root: &mut Directory) -> bool {
    #[repr(align(8))]
    struct Buffer([u8; 256]);
    let mut buffer = Buffer([0; 256]);
    let Ok(info) = root.get_info::<FileSystemVolumeLabel>(&mut buffer.0) else { return false };
    let upper = |c: u16| if (b'a' as u16..=b'z' as u16).contains(&c) { c - 32 } else { c };
    info.volume_label().iter().map(|&c| upper(u16::from(c))).eq("GENESIS".encode_utf16())
}

/// Frames for the kernel's page tables, from the firmware's allocator.
struct UefiFrames;

impl FrameSource for UefiFrames {
    fn allocate_zeroed(&mut self) -> Option<u64> {
        allocate_pages(PAGE_SIZE)
    }

    fn phys_to_virt(&self, phys: u64) -> u64 {
        phys // the firmware maps all memory at its physical address
    }
}

fn pages(bytes: u64) -> usize {
    bytes.div_ceil(PAGE_SIZE).max(1) as usize
}

/// Allocates zero-filled pages covering `bytes`. They show up as in use in
/// the kernel's memory map, so they survive into the kernel.
fn allocate_pages(bytes: u64) -> Option<u64> {
    let count = pages(bytes);
    let memory = boot::allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_DATA, count).ok()?;
    unsafe { memory.as_ptr().write_bytes(0, count * PAGE_SIZE as usize) };
    Some(memory.as_ptr() as u64)
}

/// Reads a whole file into newly allocated pages.
fn read_file(dir: &mut Directory, path: &CStr16) -> Option<&'static mut [u8]> {
    let mut file = dir.open(path, FileMode::Read, FileAttribute::empty()).ok()?.into_regular_file()?;
    file.set_position(RegularFile::END_OF_FILE).ok()?;
    let size = file.get_position().ok()?;
    file.set_position(0).ok()?;
    let buffer = unsafe { core::slice::from_raw_parts_mut(allocate_pages(size)? as *mut u8, size as usize) };
    (file.read(buffer).ok()? == buffer.len()).then_some(buffer)
}

/// Room for one directory entry; the firmware wants it 8-byte aligned.
#[repr(C, align(8))]
struct EntryBuffer([u8; 1024]);

/// With Secure Boot on, a problem with Genesis's files stops the start
/// (the firmware then tries what's next). With it off, it's said, and
/// Genesis starts anyway: whoever could change the files could as well
/// change this bootloader.
fn refuse_or_warn(secure_boot: bool, problem: &'static str) -> BootResult<()> {
    if secure_boot {
        return Err(problem);
    }
    println!("Genesis bootloader: {problem}. Secure Boot is off, so starting anyway.");
    boot::stall(Duration::from_secs(3));
    Ok(())
}

/// Loads every file in `\genesis\programs` for the kernel to run: with a
/// signed list (`manifest`), those that match it, or (Secure Boot off)
/// all of them, noting any that don't (`matched`).
fn load_programs(root: &mut Directory, boot_info: &mut BootInfo, manifest: Option<&verify::Manifest>, secure_boot: bool, matched: &mut bool) {
    let folder = root.open(cstr16!("\\genesis\\programs"), FileMode::Read, FileAttribute::empty());
    let Some(mut folder) = folder.ok().and_then(|f| f.into_directory()) else {
        return;
    };
    let mut buffer = EntryBuffer([0; 1024]);
    while boot_info.module_count < MAX_MODULES {
        let Ok(Some(entry)) = folder.read_entry(&mut buffer.0) else {
            break;
        };
        if entry.is_directory() {
            continue;
        }
        let Some(data) = read_file(&mut folder, entry.file_name()) else {
            continue;
        };
        if let Some(manifest) = manifest {
            let mut path = alloc::string::String::from("programs/");
            path.extend(char::decode_utf16(entry.file_name().to_u16_slice().iter().copied()).map(|c| c.unwrap_or('?')));
            if !manifest.matches(&path, data) {
                *matched = false;
                if secure_boot {
                    boot_info.programs_skipped += 1;
                    continue;
                }
            }
        }
        let module = &mut boot_info.modules[boot_info.module_count];
        module.phys_start = data.as_ptr() as u64;
        module.len = data.len() as u64;
        module.name = module_name(entry.file_name());
        boot_info.module_count += 1;
    }
}

/// "HELLO.ELF" becomes "hello".
fn module_name(file_name: &CStr16) -> [u8; MODULE_NAME_LEN] {
    let mut name = [0; MODULE_NAME_LEN];
    let chars = file_name.to_u16_slice().iter().take_while(|&&c| c != b'.' as u16);
    for (slot, &c) in name.iter_mut().zip(chars) {
        *slot = if c < 0x80 { (c as u8).to_ascii_lowercase() } else { b'?' };
    }
    name
}

/// Copies the kernel's segments into memory and maps each where the kernel
/// was linked to run, with the permissions it asks for: code read-only,
/// data never executable. Returns the kernel's entry point.
fn load_kernel(frames: &mut UefiFrames, tables: u64, file: &[u8], no_execute: u64) -> BootResult<u64> {
    let elf = Elf::parse(file)?;
    // (virtual start, physical start, length) of each loaded segment.
    let mut loaded = [(0, 0, 0); 16];
    let mut count = 0;
    for segment in elf.loadable() {
        let start = segment.vaddr / PAGE_SIZE * PAGE_SIZE;
        let end = (segment.vaddr + segment.mem_size).next_multiple_of(PAGE_SIZE);
        let phys = allocate_pages(end - start).ok_or(OUT_OF_MEMORY)?;
        let data = elf.segment_data(&segment).ok_or("the kernel file is truncated")?;
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), (phys + segment.vaddr - start) as *mut u8, data.len()) };

        let mut flags = 0;
        if segment.flags & PF_WRITE != 0 {
            flags |= WRITABLE;
        }
        if segment.flags & PF_EXECUTE == 0 {
            flags |= no_execute;
        }
        paging::map_range(frames, tables, start, phys..phys + (end - start), flags).ok_or(OUT_OF_MEMORY)?;
        *loaded.get_mut(count).ok_or("the kernel has too many segments")? = (start, phys, end - start);
        count += 1;
    }

    // The kernel runs exactly where it was linked, so the bias is 0, but its
    // stored addresses still have to be filled in.
    let loaded = &loaded[..count];
    let mut outside = false;
    elf.relocate(0, |vaddr, value| {
        match loaded.iter().find(|&&(start, _, len)| (start..start + len).contains(&vaddr)) {
            Some(&(start, phys, _)) => unsafe { ((phys + vaddr - start) as *mut u64).write_unaligned(value) },
            None => outside = true,
        }
    })?;
    if outside {
        return Err("the kernel has a relocation outside its segments");
    }
    Ok(elf.entry())
}

/// Converts the firmware's final memory map into the kernel's simpler one.
fn record_memory(memory_map: &impl MemoryMap, boot_info: &mut BootInfo) {
    for entry in memory_map.entries() {
        let kind = match entry.ty {
            // Nothing uses the firmware's own memory once the kernel runs.
            MemoryType::CONVENTIONAL | MemoryType::BOOT_SERVICES_CODE | MemoryType::BOOT_SERVICES_DATA => {
                MemoryKind::Free
            }
            MemoryType::LOADER_CODE | MemoryType::LOADER_DATA => MemoryKind::InUse,
            _ => MemoryKind::Reserved,
        };
        let start = entry.phys_start;
        let end = start + entry.page_count * PAGE_SIZE;
        let count = boot_info.memory_region_count;
        if let Some(last) = boot_info.memory_regions[..count].last_mut()
            && last.kind == kind
            && last.end == start
        {
            last.end = end;
        } else if count < MAX_MEMORY_REGIONS {
            boot_info.memory_regions[count] = MemoryRegion { start, end, kind };
            boot_info.memory_region_count += 1;
        }
    }
}

/// The physical address of the ACPI tables' root pointer, or 0.
fn find_rsdp() -> u64 {
    uefi::system::with_config_table(|entries| {
        let find = |guid| entries.iter().find(|e| e.guid == guid).map(|e| e.address as u64);
        find(ConfigTableEntry::ACPI2_GUID).or_else(|| find(ConfigTableEntry::ACPI_GUID)).unwrap_or(0)
    })
}

/// Where the firmware loaded this bootloader.
fn own_image() -> BootResult<Range<u64>> {
    let image = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle())
        .map_err(|_| "can't find the bootloader in memory")?;
    let (base, size) = image.info();
    Ok(base as u64 / PAGE_SIZE * PAGE_SIZE..(base as u64 + size).next_multiple_of(PAGE_SIZE))
}

/// The screen size to aim for: what `\genesis\display.txt` says (such as
/// "1280x800"), if the boot drive has it, or `DEFAULT_RESOLUTION`.
fn wanted_resolution(root: &mut Directory) -> (usize, usize) {
    let Some(file) = read_file(root, cstr16!("\\genesis\\display.txt")) else {
        return DEFAULT_RESOLUTION;
    };
    let wanted = core::str::from_utf8(file).ok().and_then(|text| {
        let (width, height) = text.trim().split_once(['x', 'X'])?;
        Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
    });
    // Nothing points into the file any more.
    let _ = unsafe { boot::free_pages(NonNull::from(&mut *file).cast(), pages(file.len() as u64)) };
    wanted.filter(|&(width, height): &(usize, usize)| width >= 640 && height >= 480).unwrap_or(DEFAULT_RESOLUTION)
}

/// Switches to the screen mode that best fits `wanted` and describes its
/// framebuffer. The best fit has `wanted`'s shape (so the picture fills a
/// display of that shape without black bars), then is as big as possible
/// without being bigger.
fn take_framebuffer(wanted: (usize, usize)) -> uefi::Result<Framebuffer> {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>()?;
    let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(handle)?;

    let fits = |m: &uefi::proto::console::gop::Mode| {
        let (w, h) = m.info().resolution();
        matches!(m.info().pixel_format(), PixelFormat::Rgb | PixelFormat::Bgr) && w <= wanted.0 && h <= wanted.1
    };
    let largest = gop.modes().filter(fits).map(|m| m.info().resolution().0 * m.info().resolution().1).max().unwrap_or(0);
    let best_mode = gop.modes().filter(fits).max_by_key(|m| {
        let (w, h) = m.info().resolution();
        // Within 2% of the wanted width-to-height ratio counts as the same
        // shape; it wins unless it's far smaller than the largest that fits.
        let same_shape = (w * wanted.1).abs_diff(h * wanted.0) * 50 <= h * wanted.0;
        (same_shape && w * h * 10 >= largest * 6, w * h)
    });
    if let Some(mode) = best_mode {
        gop.set_mode(&mode)?;
    }

    let info = gop.current_mode_info();
    let pixel_order = match info.pixel_format() {
        PixelFormat::Rgb => PixelOrder::Rgb,
        PixelFormat::Bgr => PixelOrder::Bgr,
        _ => return Err(Status::UNSUPPORTED.into()),
    };
    let (width, height) = info.resolution();
    Ok(Framebuffer {
        phys_base: gop.frame_buffer().as_mut_ptr() as u64,
        width,
        height,
        stride: info.stride(),
        pixel_order,
    })
}

/// Activates the kernel's page tables and stack and calls its entry point
/// with the `BootInfo` address as its argument. Interrupts go off first:
/// the firmware's interrupt table won't exist in the kernel's page tables.
unsafe fn enter_kernel(tables: u64, stack_top: u64, entry: u64, boot_info: u64) -> ! {
    // Only touch registers given as operands here: the compiler may have
    // put one of these values in any other register, even RBP.
    unsafe {
        asm!(
            "cli",
            "mov cr3, {tables}",
            "mov rsp, {stack}",
            "call {entry}",
            "ud2",
            tables = in(reg) tables,
            stack = in(reg) stack_top,
            entry = in(reg) entry,
            in("rdi") boot_info,
            options(noreturn),
        )
    }
}
