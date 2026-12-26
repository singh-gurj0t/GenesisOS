//! A minimal reader for ELF executables: just enough to load the kernel and
//! programs, which are 64-bit x86 executables and usually
//! position-independent.

use core::mem::size_of;

pub const PF_EXECUTE: u32 = 1;
pub const PF_WRITE: u32 = 2;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_NOTE: u32 = 4;
const PT_PHDR: u32 = 6;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;
const DT_NULL: u64 = 0;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const R_X86_64_RELATIVE: u32 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct FileHeader {
    ident: [u8; 16],
    kind: u16,
    machine: u16,
    version: u32,
    entry: u64,
    program_headers: u64,
    section_headers: u64,
    flags: u32,
    header_size: u16,
    program_header_size: u16,
    program_header_count: u16,
    section_header_size: u16,
    section_header_count: u16,
    section_names_index: u16,
}

/// A program header: one piece of the file to put in memory.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Segment {
    kind: u32,
    pub flags: u32,
    /// Where its bytes are in the file.
    pub offset: u64,
    /// The address the segment was linked to run at.
    pub vaddr: u64,
    paddr: u64,
    pub file_size: u64,
    /// Bytes in memory; anything past `file_size` is zero-filled.
    pub mem_size: u64,
    align: u64,
}

pub struct Elf<'a> {
    data: &'a [u8],
    header: FileHeader,
}

impl<'a> Elf<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Elf<'a>, &'static str> {
        let header: FileHeader = read(data, 0).ok_or("file too small to be a program")?;
        if header.ident[..4] != *b"\x7fELF" {
            return Err("not an ELF program");
        }
        if header.ident[4] != 2 || header.ident[5] != 1 || header.machine != EM_X86_64 {
            return Err("not a 64-bit x86 program");
        }
        if header.kind != ET_EXEC && header.kind != ET_DYN {
            return Err("not an executable");
        }
        if header.program_header_size as usize != size_of::<Segment>() {
            return Err("unexpected program header size");
        }
        Ok(Elf { data, header })
    }

    pub fn entry(&self) -> u64 {
        self.header.entry
    }

    /// Whether the program can run at any address (and so must be relocated).
    pub fn is_position_independent(&self) -> bool {
        self.header.kind == ET_DYN
    }

    /// The program that loads this one and the libraries it uses (a
    /// dynamically linked Linux program's "/lib64/ld-linux-x86-64.so.2"),
    /// if it names one.
    pub fn interpreter(&self) -> Option<&'a [u8]> {
        let segment = self.segments().find(|s| s.kind == PT_INTERP)?;
        let path = self.segment_data(&segment)?;
        Some(path.split(|&b| b == 0).next().unwrap_or(path))
    }

    /// Whether the program carries an ELF note from `owner` (Genesis's own
    /// programs carry one named "Genesis").
    pub fn has_note(&self, owner: &[u8]) -> bool {
        self.segments().filter(|s| s.kind == PT_NOTE).filter_map(|s| self.segment_data(&s)).any(|mut notes| {
            // Each note: name size, description size, type, then the name
            // and the description, each padded to 4 bytes.
            while let Some([name_size, desc_size, _]) = read::<[u32; 3]>(notes, 0) {
                let name_end = 12 + name_size as usize;
                let Some(name) = notes.get(12..name_end) else { return false };
                if name.strip_suffix(&[0]).unwrap_or(name) == owner {
                    return true;
                }
                let next = name_end.next_multiple_of(4) + (desc_size as usize).next_multiple_of(4);
                let Some(rest) = notes.get(next..) else { return false };
                notes = rest;
            }
            false
        })
    }

    /// Where the program headers are once the program is in memory (before
    /// any `bias`), and how many there are: a Linux program is told, to
    /// find its thread-local storage.
    pub fn program_headers_in_memory(&self) -> Option<(u64, u16)> {
        let at = match self.segments().find(|s| s.kind == PT_PHDR) {
            Some(phdr) => phdr.vaddr,
            None => {
                let offset = self.header.program_headers;
                let segment = self.loadable().find(|s| (s.offset..s.offset.saturating_add(s.file_size)).contains(&offset))?;
                segment.vaddr + (offset - segment.offset)
            }
        };
        Some((at, self.header.program_header_count))
    }

    fn segments(&self) -> impl Iterator<Item = Segment> + '_ {
        let start = self.header.program_headers as usize;
        (0..self.header.program_header_count as usize)
            .filter_map(move |i| read(self.data, start.checked_add(i * size_of::<Segment>())?))
    }

    /// How much of the file, from its start, holds everything a loader
    /// reads: the headers, and every segment's bytes (the dynamic section
    /// and relocations are in them). What linkers put after that, such as
    /// debug information, isn't needed to run the program. `Err` if the
    /// program headers aren't all in the bytes given.
    pub fn loaded_size(&self) -> Result<u64, &'static str> {
        let headers = self.header.program_headers.checked_add(self.header.program_header_count as u64 * size_of::<Segment>() as u64).ok_or("malformed program headers")?;
        if headers > self.data.len() as u64 {
            return Err("the program headers aren't where they should be");
        }
        self.segments().try_fold(headers, |end, segment| Ok(end.max(segment.offset.checked_add(segment.file_size).ok_or("malformed program headers")?)))
    }

    /// How much of the file, from its start, holds what says how it's to be
    /// loaded: the headers, the loader's name and the notes. (The segments'
    /// bytes may be after that.) `Err` as for `loaded_size`.
    pub fn described_size(&self) -> Result<u64, &'static str> {
        self.loaded_size()?;
        let headers = self.header.program_headers + self.header.program_header_count as u64 * size_of::<Segment>() as u64;
        Ok(self.segments().filter(|s| s.kind == PT_INTERP || s.kind == PT_NOTE).fold(headers, |end, s| end.max(s.offset + s.file_size)))
    }

    /// The segments that must be loaded into memory.
    pub fn loadable(&self) -> impl Iterator<Item = Segment> + '_ {
        self.segments().filter(|s| s.kind == PT_LOAD)
    }

    /// The bytes of `segment` that come from the file.
    pub fn segment_data(&self, segment: &Segment) -> Option<&'a [u8]> {
        self.bytes(segment.offset, segment.file_size)
    }

    /// `count` bytes of the file from `offset` on, if they're in the bytes
    /// given.
    pub fn bytes(&self, offset: u64, count: u64) -> Option<&'a [u8]> {
        let start = offset as usize;
        self.data.get(start..start.checked_add(count as usize)?)
    }

    /// Fixes up absolute addresses for a program loaded `bias` bytes above
    /// where it was linked, calling `write(address, value)` for each one.
    /// The addresses come from the file: the caller must check each lies
    /// inside the program's own memory before writing there.
    pub fn relocate(&self, bias: u64, mut write: impl FnMut(u64, u64)) -> Result<(), &'static str> {
        let Some(dynamic) = self.segments().find(|s| s.kind == PT_DYNAMIC) else {
            return Ok(());
        };
        let (mut table, mut size, mut entry_size) = (None, 0, 24);
        for i in 0usize.. {
            let at = (dynamic.offset as usize).checked_add(i * 16).ok_or("truncated dynamic section")?;
            let [tag, value]: [u64; 2] = read(self.data, at).ok_or("truncated dynamic section")?;
            match tag {
                DT_NULL => break,
                DT_RELA => table = Some(value),
                DT_RELASZ => size = value,
                DT_RELAENT => entry_size = value,
                _ => {}
            }
        }
        let Some(table) = table else { return Ok(()) };
        // Relocations are 24 bytes (anything else is a malformed file, and
        // zero would divide by zero), and can't be more than the file holds.
        if entry_size != 24 || size > self.data.len() as u64 {
            return Err("malformed relocations");
        }
        let offset = self.file_offset(table).ok_or("relocations outside the file")?;
        for i in 0..size / entry_size {
            let at = offset.checked_add(i * entry_size).ok_or("truncated relocations")?;
            let [address, info, addend]: [u64; 3] = read(self.data, at as usize).ok_or("truncated relocations")?;
            if info as u32 != R_X86_64_RELATIVE {
                return Err("unsupported relocation type");
            }
            write(address.wrapping_add(bias), addend.wrapping_add(bias));
        }
        Ok(())
    }

    /// Converts a linked address into an offset in the file.
    fn file_offset(&self, vaddr: u64) -> Option<u64> {
        self.loadable()
            .find(|s| (s.vaddr..s.vaddr.saturating_add(s.file_size)).contains(&vaddr))
            .map(|s| vaddr - s.vaddr + s.offset)
    }
}

/// Reads a plain-data value (integers and arrays of them) from `data`.
fn read<T: Copy>(data: &[u8], offset: usize) -> Option<T> {
    let bytes = data.get(offset..offset.checked_add(size_of::<T>())?)?;
    Some(unsafe { bytes.as_ptr().cast::<T>().read_unaligned() })
}
