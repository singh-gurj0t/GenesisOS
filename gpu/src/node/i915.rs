//! i915's own calls (Linux's `include/uapi/drm/i915_drm.h`; what each
//! answers, and which errors, follow `drivers/gpu/drm/i915`): what the chip
//! is, buffers, address spaces, contexts, and running a batch.
//!
//! Left out, answered as a kernel without them would: relocations (Linux
//! refuses them on this chip too), lending a program's own memory to the
//! GPU, mapping through the aperture, fences passed as files, performance
//! counters, the video engines.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::calls::*;
use super::*;

pub const NAME: &str = "i915";
pub const DATE: &str = "20230929";
pub const DESCRIPTION: &str = "Intel Graphics";
pub const VERSION: (u32, u32, u32) = (1, 6, 0);

/// Engine classes, as programs name them.
pub const RENDER: u16 = 0;
pub const COPY: u16 = 1;

/// The most dual subslices, and EUs in each, Xe-LP has.
const MOST_DSS: u32 = 6;
const MOST_EUS: u32 = 16;

/// Extensions in a call's chain, at most.
const MOST_EXTENSIONS: usize = 512;

/// One program's contexts and address spaces.
pub(super) struct Client {
    contexts: BTreeMap<u32, Context>,
    /// Address spaces the program has a number for.
    spaces: Handles,
    next_context: u32,
}

struct Context {
    space: u32,
    /// What the engines keep of it, by which engine of its a batch asked
    /// for: made when one first does.
    running: BTreeMap<u16, u32>,
    /// The engines a batch picks from by number, if the program gave a list.
    engines: Option<Vec<Option<u16>>>,
    recoverable: bool,
    bannable: bool,
    persistent: bool,
    error_capture: bool,
    priority: i32,
    /// Batches of its that got stuck.
    stuck: u32,
    banned: bool,
}

impl Context {
    fn new(space: u32) -> Context {
        Context { space, running: BTreeMap::new(), engines: None, recoverable: true, bannable: true, persistent: true, error_capture: true, priority: 0, stuck: 0, banned: false }
    }
}

impl Client {
    /// Context 0 is there from the start, with an address space of its own.
    pub fn new(space: u32) -> Client {
        Client { contexts: BTreeMap::from([(0, Context::new(space))]), spaces: Handles::new(), next_context: 1 }
    }

    /// What the engines keep of all its contexts.
    pub fn running(&self) -> Vec<u32> {
        self.contexts.values().flat_map(|context| context.running.values().copied()).collect()
    }

    /// The address spaces it holds, each as often as it does.
    pub fn spaces_held(&self) -> Vec<u32> {
        self.contexts.values().map(|context| context.space).chain(self.spaces.by_handle.values().copied()).collect()
    }
}

// GETPARAM's.
const PARAMETERS: &[(u32, &str)] = &[
    (4, "CHIPSET_ID"),
    (5, "HAS_GEM"),
    (6, "NUM_FENCES_AVAIL"),
    (7, "HAS_OVERLAY"),
    (10, "HAS_BSD"),
    (11, "HAS_BLT"),
    (17, "HAS_LLC"),
    (18, "HAS_ALIASING_PPGTT"),
    (19, "HAS_WAIT_TIMEOUT"),
    (20, "HAS_SEMAPHORES"),
    (22, "HAS_VEBOX"),
    (23, "HAS_SECURE_BATCHES"),
    (25, "HAS_EXEC_NO_RELOC"),
    (26, "HAS_EXEC_HANDLE_LUT"),
    (27, "HAS_WT"),
    (28, "CMD_PARSER_VERSION"),
    (30, "MMAP_VERSION"),
    (31, "HAS_BSD2"),
    (32, "REVISION"),
    (33, "SUBSLICE_TOTAL"),
    (34, "EU_TOTAL"),
    (35, "HAS_GPU_RESET"),
    (36, "HAS_RESOURCE_STREAMER"),
    (37, "HAS_EXEC_SOFTPIN"),
    (38, "HAS_POOLED_EU"),
    (39, "MIN_EU_IN_POOL"),
    (40, "MMAP_GTT_VERSION"),
    (41, "HAS_SCHEDULER"),
    (42, "HUC_STATUS"),
    (43, "HAS_EXEC_ASYNC"),
    (44, "HAS_EXEC_FENCE"),
    (45, "HAS_EXEC_CAPTURE"),
    (46, "SLICE_MASK"),
    (47, "SUBSLICE_MASK"),
    (48, "HAS_EXEC_BATCH_FIRST"),
    (49, "HAS_EXEC_FENCE_ARRAY"),
    (50, "HAS_CONTEXT_ISOLATION"),
    (51, "CS_TIMESTAMP_FREQUENCY"),
    (52, "MMAP_GTT_COHERENT"),
    (53, "HAS_EXEC_SUBMIT_FENCE"),
    (54, "PERF_REVISION"),
    (55, "HAS_EXEC_TIMELINE_FENCES"),
    (56, "HAS_USERPTR_PROBE"),
    (57, "OA_TIMESTAMP_FREQUENCY"),
    (58, "PXP_STATUS"),
    (59, "HAS_CONTEXT_FREQ_HINT"),
];

/// What GETPARAM answers for `parameter`.
fn parameter(facts: &Facts, parameter: u32) -> Result<i32, Errno> {
    Ok(match parameter {
        1..=3 | 14 => return Err(ENODEV),
        4 => facts.device as i32,
        32 => facts.revision as i32,
        // Aperture fences, the overlay, video engines, a write-through
        // cache, batches that may do anything, the command parser older
        // chips need, resource streamer, pooled EUs: none.
        6 | 7 | 10 | 22 | 23 | 27 | 28 | 31 | 36 | 38 | 39 => 0,
        // The blitter; a last-level cache shared with the processor.
        11 | 17 => 1,
        // Page tables of a context's own.
        18 => 2,
        // Batches wait for one another only by running in turn.
        20 => 0,
        33 => facts.fuses.dss.count_ones() as i32,
        34 => facts.fuses.eus as i32,
        // A stuck engine is reset by itself.
        35 => 2,
        40 => 4,
        // A scheduler, which knows priorities.
        41 => 0b11,
        // Their firmware isn't loaded.
        42 | 58 => return Err(ENODEV),
        46 => facts.slice_mask as i32,
        47 => facts.fuses.dss as i32,
        // Contexts don't see what others left, on either engine.
        50 => 1 << RENDER | 1 << COPY,
        51 | 57 => facts.timestamp_hz as i32,
        // Fences as files, and a program's own memory.
        44 | 53 | 56 => 0,
        // (Linux answers this one so without the GuC's scheduling.)
        59 => -EINVAL,
        5 | 8 | 9 | 12 | 13 | 15 | 16 | 19 | 21 | 24..=26 | 29 | 30 | 37 | 43 | 45 | 48 | 49 | 52 | 55 => 1,
        _ => return Err(EINVAL),
    })
}

/// One of a call's extensions: its number, and what follows its header.
struct Extension {
    name: u32,
    address: u64,
}

/// Its header: the next one's address, its number, flags and room.
const EXTENSION_HEADER: usize = 32;

/// The chain of extensions at `address`.
fn extensions<H: Host>(host: &mut H, mut address: u64) -> Result<Vec<Extension>, Errno> {
    let mut chain = Vec::new();
    while address != 0 {
        if chain.len() >= MOST_EXTENSIONS {
            return Err(E2BIG);
        }
        let header = copy_in(host, address, 1, EXTENSION_HEADER)?;
        if header[12..].iter().any(|&byte| byte != 0) {
            return Err(EINVAL);
        }
        chain.push(Extension { name: u32_at(&header, 8), address: address + EXTENSION_HEADER as u64 });
        address = u64_at(&header, 0);
    }
    Ok(chain)
}

/// A batch call's flags.
mod exec {
    pub const ENGINE: u64 = 0x3F;
    pub const SECURE: u64 = 1 << 9;
    pub const NO_RELOC: u64 = 1 << 11;
    pub const HANDLE_LUT: u64 = 1 << 12;
    pub const BATCH_FIRST: u64 = 1 << 18;
    pub const FENCE_ARRAY: u64 = 1 << 19;
    pub const USE_EXTENSIONS: u64 = 1 << 21;
    pub const KNOWN: u64 = ENGINE | NO_RELOC | HANDLE_LUT | BATCH_FIRST | FENCE_ARRAY | USE_EXTENSIONS;
}

/// A buffer a batch uses: which of its flags are allowed, and the one that
/// says the program placed it itself.
const OBJECT_BYTES: usize = 56;
const OBJECT_NEEDS_GGTT: u64 = 1 << 1;
const OBJECT_PINNED: u64 = 1 << 4;
const OBJECT_PAD_TO_SIZE: u64 = 1 << 5;
const OBJECT_KNOWN: u64 = 0xFF;

const FENCE_WAIT: u32 = 1 << 0;
const FENCE_SIGNAL: u32 = 1 << 1;

/// An address without its sign: programs give 48-bit addresses with bit 47
/// repeated above it.
fn plain(address: u64) -> Option<u64> {
    let plain = address & (vm::TOP - 1);
    let canonical = ((address << 16) as i64 >> 16) as u64;
    (address == plain || address == canonical).then_some(plain)
}

impl<M: Clone + PartialEq> Node<M> {
    pub(super) fn i915_call<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, client: u32, number: u8, argument: &mut Argument, note: &mut Note) -> Answer {
        match number {
            GETPARAM => {
                let (which, to) = (argument.u32(0), argument.u64(8));
                match PARAMETERS.iter().find(|parameter| parameter.0 == which) {
                    Some((_, name)) => note.add(name),
                    None => note.add(&format!("{which}")),
                }
                let value = parameter(&self.facts, which)?;
                host.write(to, &value.to_le_bytes())?;
                note.add(&if which == 4 { format!("{value:#x}") } else { format!("{value}") });
                DONE
            }
            QUERY => self.query(host, argument, note),
            GEM_CREATE => {
                let (handle, size) = self.new_buffer(host, client, argument.u64(0))?;
                argument.set_u64(0, size);
                argument.set_u32(8, handle);
                note.add(&format!("{} -> handle {handle}", bytes_text(size)));
                DONE
            }
            GEM_CREATE_EXT => {
                if argument.u32(12) & !1 != 0 {
                    return Err(EINVAL);
                }
                for extension in extensions(host, argument.u64(16))? {
                    match extension.name {
                        // Where it may be: ordinary memory is all there is.
                        0 => {
                            let regions = copy_in(host, extension.address, 1, 16)?;
                            let list = copy_in(host, u64_at(&regions, 8), u32_at(&regions, 4) as usize, 4)?;
                            if list.is_empty() || list.iter().any(|&byte| byte != 0) {
                                return Err(EINVAL);
                            }
                        }
                        // Protected content, and a cache setting (Linux has
                        // that from version 12.70 on).
                        1 | 2 => {
                            note.add(&format!("extension {}", extension.name));
                            return Err(ENODEV);
                        }
                        _ => return Err(EINVAL),
                    }
                }
                let (handle, size) = self.new_buffer(host, client, argument.u64(0))?;
                argument.set_u64(0, size);
                argument.set_u32(8, handle);
                note.add(&format!("{} -> handle {handle}", bytes_text(size)));
                DONE
            }
            GEM_MMAP_OFFSET => {
                let (handle, kind) = (argument.u32(0), argument.u64(16));
                let kinds = ["aperture", "write-combining", "write-back", "uncached"];
                note.add(&format!("handle {handle}, {}", kinds.get(kind as usize).copied().unwrap_or("another way")));
                match kind {
                    0 | 4 => return Err(ENODEV),
                    1..=3 => {}
                    _ => return Err(EINVAL),
                }
                if argument.u64(24) != 0 {
                    return Err(EINVAL);
                }
                let offset = self.buffer(client, handle)?.1.map_page * PAGE;
                argument.set_u64(8, offset);
                DONE
            }
            GEM_PREAD | GEM_PWRITE => {
                let (handle, offset, size, address) = (argument.u32(0), argument.u64(8), argument.u64(16), argument.u64(24));
                note.add(&format!("handle {handle}, {size} bytes at {offset:#x}"));
                let (_, buffer) = self.buffer(client, handle)?;
                if offset.checked_add(size).is_none_or(|end| end > buffer.size) {
                    return Err(EINVAL);
                }
                let memory = buffer.memory.clone();
                let mut piece = [0; 512];
                let mut done = 0;
                while done < size {
                    let count = (size - done).min(piece.len() as u64) as usize;
                    let right = if number == GEM_PREAD {
                        let right = host.read_memory(&memory, offset + done, &mut piece[..count]);
                        host.write(address + done, &piece[..count])?;
                        right
                    } else {
                        host.read(address + done, &mut piece[..count])?;
                        host.write_memory(&memory, offset + done, &piece[..count])
                    };
                    if !right {
                        return Err(EFAULT);
                    }
                    done += count as u64;
                }
                DONE
            }
            // Nothing is ever left running, and the processor's caches see
            // what the GPU writes: there's nothing to wait for or to flush.
            GEM_SET_DOMAIN | GEM_SW_FINISH | GEM_SET_CACHING => {
                let handle = argument.u32(0);
                note.add(&format!("handle {handle}"));
                self.buffer(client, handle)?;
                if number == GEM_SET_CACHING && argument.u32(4) > 2 {
                    return Err(EINVAL);
                }
                DONE
            }
            GEM_GET_CACHING => {
                self.buffer(client, argument.u32(0))?;
                argument.set_u32(4, 1);
                DONE
            }
            GEM_BUSY => {
                let handle = argument.u32(0);
                note.add(&format!("handle {handle}: no"));
                self.buffer(client, handle)?;
                argument.set_u32(4, 0);
                DONE
            }
            GEM_WAIT => {
                let handle = argument.u32(0);
                note.add(&format!("handle {handle}"));
                if argument.u32(4) != 0 {
                    return Err(EINVAL);
                }
                self.buffer(client, handle)?;
                DONE
            }
            GEM_THROTTLE => DONE,
            GEM_MADVISE => {
                let (handle, advice) = (argument.u32(0), argument.u32(4));
                note.add(&format!("handle {handle}, {}", if advice == 0 { "needed" } else { "not needed" }));
                if advice > 1 {
                    return Err(EINVAL);
                }
                self.buffer(client, handle)?;
                // (It's kept either way.)
                argument.set_u32(8, 1);
                DONE
            }
            GEM_GET_APERTURE => {
                argument.set_u64(0, self.facts.ggtt);
                argument.set_u64(8, self.facts.ggtt);
                note.add(&bytes_text(self.facts.ggtt));
                DONE
            }
            // What tiling a buffer has is between programs: the kernel
            // knows it only on chips whose aperture undoes it.
            GEM_SET_TILING | GEM_GET_TILING => Err(EOPNOTSUPP),
            GEM_USERPTR | GEM_MMAP | PERF_OPEN | PERF_ADD_CONFIG | PERF_REMOVE_CONFIG => Err(ENODEV),
            REG_READ => {
                // The render engine's timestamp, the only one Linux lets
                // programs read here; bit 0 asks for an old chip's way.
                let register = argument.u64(0) & !1;
                note.add(&format!("{register:#x}"));
                if register != (crate::regs::RENDER_BASE + crate::regs::RING_TIMESTAMP) as u64 {
                    return Err(EINVAL);
                }
                argument.set_u64(8, crate::info::timestamp_awake(hw));
                DONE
            }
            GEM_VM_CREATE => {
                if argument.u32(8) != 0 {
                    return Err(EINVAL);
                }
                if !extensions(host, argument.u64(0))?.is_empty() {
                    return Err(EINVAL);
                }
                if self.client(client).i915.spaces.by_handle.len() >= MOST_HANDLES {
                    return Err(ENOSPC);
                }
                let space = self.new_space(hw).ok_or(ENOMEM)?;
                let id = self.client(client).i915.spaces.add(space);
                argument.set_u32(12, id);
                note.add(&format!("-> address space {id}"));
                DONE
            }
            GEM_VM_DESTROY => {
                let id = argument.u32(12);
                note.add(&format!("address space {id}"));
                if argument.u32(8) != 0 || argument.u64(0) != 0 {
                    return Err(EINVAL);
                }
                let space = self.client(client).i915.spaces.by_handle.remove(&id).ok_or(ENOENT)?;
                self.release_space(hw, space);
                DONE
            }
            GEM_CONTEXT_CREATE => self.create_context(hw, host, client, argument, note),
            GEM_CONTEXT_DESTROY => {
                let id = argument.u32(0);
                note.add(&format!("context {id}"));
                if argument.u32(4) != 0 {
                    return Err(EINVAL);
                }
                // (Context 0 stays.)
                if id == 0 {
                    return Err(ENOENT);
                }
                let context = self.client(client).i915.contexts.remove(&id).ok_or(ENOENT)?;
                context.running.values().for_each(|&running| hw.end(running));
                self.release_space(hw, context.space);
                DONE
            }
            GEM_CONTEXT_SETPARAM => {
                let id = argument.u32(0);
                note.add(&format!("context {id}:"));
                self.context(client, id)?;
                self.set_context(hw, host, client, id, [argument.u32(4) as u64, argument.u64(8), argument.u64(16)], note)?;
                DONE
            }
            GEM_CONTEXT_GETPARAM => {
                let (id, which) = (argument.u32(0), argument.u64(8));
                note.add(&format!("context {id}: {}", context_parameter(which)));
                let context = self.context(client, id)?;
                let space = context.space;
                let value = match which {
                    0x3 => vm::TOP,
                    0x4 => !context.error_capture as u64,
                    0x5 => context.bannable as u64,
                    0x6 => context.priority as i64 as u64,
                    0x8 => context.recoverable as u64,
                    // A number for its address space, new each time.
                    0x9 => {
                        self.spaces.get_mut(&space).ok_or(ENOENT)?.holders += 1;
                        self.client(client).i915.spaces.add(space) as u64
                    }
                    0xB => context.persistent as u64,
                    0xD => 0,
                    _ => return Err(EINVAL),
                };
                argument.set_u32(4, 0);
                argument.set_u64(16, value);
                note.add(&format!("{value:#x}"));
                DONE
            }
            GET_RESET_STATS => {
                let id = argument.u32(0);
                if argument.u32(4) != 0 || argument.u32(20) != 0 {
                    return Err(EINVAL);
                }
                let stuck = self.context(client, id)?.stuck;
                argument.set_u32(8, 0);
                argument.set_u32(12, stuck);
                argument.set_u32(16, 0);
                note.add(&format!("context {id}: {stuck} batches stuck"));
                DONE
            }
            GEM_EXECBUFFER2 => self.execute(hw, host, client, argument, note),
            _ => Err(EINVAL),
        }
    }

    fn context(&mut self, client: u32, id: u32) -> Result<&mut Context, Errno> {
        self.client(client).i915.contexts.get_mut(&id).ok_or(ENOENT)
    }

    // What the chip is.

    /// QUERY: a list of questions, each with a buffer for its answer, or
    /// with none, to ask how long that would be.
    fn query<H: Host<Memory = M>>(&mut self, host: &mut H, argument: &mut Argument, note: &mut Note) -> Answer {
        const ITEM: u64 = 24;
        let (count, flags, items) = (argument.u32(0), argument.u32(4), argument.u64(8));
        if flags != 0 {
            return Err(EINVAL);
        }
        for n in 0..count as u64 {
            let item = copy_in(host, items + n * ITEM, 1, ITEM as usize)?;
            let (which, room, flags, to) = (u64_at(&item, 0), u32_at(&item, 8) as i32, u32_at(&item, 12), u64_at(&item, 16));
            let names = ["TOPOLOGY_INFO", "ENGINE_INFO", "PERF_CONFIG", "MEMORY_REGIONS", "HWCONFIG_BLOB", "GEOMETRY_SUBSLICES", "GUC_SUBMISSION_VERSION"];
            if which == 0 {
                return Err(EINVAL);
            }
            note.add(names.get(which as usize - 1).copied().unwrap_or("?"));
            let answer = match which {
                1 if flags == 0 => Ok(self.topology()),
                2 if flags == 0 => Ok(self.engines()),
                4 if flags == 0 => Ok(self.regions()),
                1 | 2 | 4 => Err(EINVAL),
                3 | 5..=7 => Err(ENODEV),
                _ => Err(EINVAL),
            };
            let length = match answer {
                Err(errno) => -errno,
                Ok(answer) if room == 0 => answer.len() as i32,
                Ok(answer) if (room as i64) < answer.len() as i64 => -EINVAL,
                Ok(answer) => {
                    host.write(to, &answer)?;
                    answer.len() as i32
                }
            };
            match length {
                0.. => note.add(&format!("{length} bytes{}", if room == 0 { " needed" } else { "" })),
                _ => note.add(&error_name(-length)),
            }
            if length != room {
                host.write(items + n * ITEM + 8, &length.to_le_bytes())?;
            }
        }
        DONE
    }

    /// Which slices, dual subslices and EUs there are, by bits.
    fn topology(&self) -> Vec<u8> {
        let eu_bytes = MOST_EUS.div_ceil(8) as u16;
        let mut answer = Vec::new();
        for value in [0, 1, MOST_DSS as u16, MOST_EUS as u16, 1, 1, 2, eu_bytes] {
            answer.extend_from_slice(&value.to_le_bytes());
        }
        answer.push(self.facts.slice_mask);
        answer.push(self.facts.fuses.dss as u8);
        for dss in 0..MOST_DSS {
            let there = self.facts.fuses.dss & 1 << dss != 0;
            answer.extend_from_slice(&if there { self.facts.eu_mask } else { 0 }.to_le_bytes());
        }
        answer
    }

    /// The engines programs may use: one to draw, one to copy.
    fn engines(&self) -> Vec<u8> {
        const HAS_LOGICAL_INSTANCE: u64 = 1;
        let classes = [RENDER, COPY];
        let mut answer = vec![0; 16];
        answer[0] = classes.len() as u8;
        for class in classes {
            let mut engine = [0; 56];
            engine[..2].copy_from_slice(&class.to_le_bytes());
            engine[8..16].copy_from_slice(&HAS_LOGICAL_INSTANCE.to_le_bytes());
            answer.extend_from_slice(&engine);
        }
        answer
    }

    /// The memory buffers can be in: only the computer's.
    fn regions(&self) -> Vec<u8> {
        let mut answer = vec![0; 16 + 88];
        answer[0] = 1;
        // How much there is, and how much is free (as Linux tells those who
        // may not know), then the same of what the processor reaches.
        for at in [24, 32, 40, 48] {
            answer[at..at + 8].copy_from_slice(&self.facts.memory.to_le_bytes());
        }
        answer
    }

    // Contexts.

    fn create_context<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, client: u32, argument: &mut Argument, note: &mut Note) -> Answer {
        const USE_EXTENSIONS: u32 = 1 << 0;
        const SINGLE_TIMELINE: u32 = 1 << 1;
        let flags = argument.u32(4);
        if flags & !(USE_EXTENSIONS | SINGLE_TIMELINE) != 0 {
            return Err(EINVAL);
        }
        if self.client(client).i915.contexts.len() >= MOST_HANDLES {
            return Err(ENOSPC);
        }
        let space = self.new_space(hw).ok_or(ENOMEM)?;
        let contexts = &mut self.client(client).i915;
        let id = contexts.next_context;
        contexts.next_context += 1;
        contexts.contexts.insert(id, Context::new(space));
        let set = if flags & USE_EXTENSIONS != 0 { self.extend_context(hw, host, client, id, argument.u64(8), note) } else { Ok(()) };
        if let Err(errno) = set {
            if let Some(context) = self.client(client).i915.contexts.remove(&id) {
                self.release_space(hw, context.space);
            }
            return Err(errno);
        }
        argument.set_u32(0, id);
        note.add(&format!("-> context {id}"));
        DONE
    }

    /// Settings given with a new context, each an extension with what
    /// SETPARAM takes.
    fn extend_context<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, client: u32, id: u32, chain: u64, note: &mut Note) -> Result<(), Errno> {
        for extension in extensions(host, chain)? {
            if extension.name != 0 {
                return Err(EINVAL);
            }
            let setting = copy_in(host, extension.address, 1, 24)?;
            if u32_at(&setting, 0) != 0 {
                return Err(EINVAL);
            }
            self.set_context(hw, host, client, id, [u32_at(&setting, 4) as u64, u64_at(&setting, 8), u64_at(&setting, 16)], note)?;
        }
        Ok(())
    }

    /// Sets one of a context's parameters: how big its value is (0 if it's
    /// the number itself), which, and the value.
    fn set_context<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, client: u32, id: u32, [size, which, value]: [u64; 3], note: &mut Note) -> Result<(), Errno> {
        note.add(&format!("{} {value:#x}", context_parameter(which)));
        // (Once it's been used, it stays where it is.)
        if matches!(which, 0x9 | 0xA) && !self.context(client, id)?.running.is_empty() {
            return Err(EINVAL);
        }
        let number = |right: bool| if size == 0 && right { Ok(()) } else { Err(EINVAL) };
        match which {
            0x4 => {
                number(true)?;
                self.context(client, id)?.error_capture = value == 0;
            }
            0x5 => {
                number(true)?;
                // (Only an administrator may ask not to be banned.)
                if value == 0 {
                    return Err(EPERM);
                }
                self.context(client, id)?.bannable = true;
            }
            0x6 => {
                let priority = value as i64;
                number((-1023..=1023).contains(&priority))?;
                if priority > 0 {
                    return Err(EPERM);
                }
                self.context(client, id)?.priority = priority as i32;
            }
            0x8 => {
                number(true)?;
                self.context(client, id)?.recoverable = value != 0;
            }
            0x9 => {
                number(true)?;
                let space = u32::try_from(value).ok().and_then(|value| self.client(client).i915.spaces.get(value)).ok_or(ENOENT)?;
                self.spaces.get_mut(&space).ok_or(ENOENT)?.holders += 1;
                let old = core::mem::replace(&mut self.context(client, id)?.space, space);
                self.release_space(hw, old);
            }
            0xA => {
                // Its extensions' address, then each engine's class and
                // which of that class.
                if size < 8 || size % 4 != 0 || size > 8 + 4 * 64 {
                    return Err(EINVAL);
                }
                let list = copy_in(host, value, 1, size as usize)?;
                if u64_at(&list, 0) != 0 {
                    // Several engines behind one number, or tied together.
                    return Err(ENODEV);
                }
                let mut engines = Vec::new();
                for engine in list[8..].chunks_exact(4) {
                    engines.push(match (u16_at(engine, 0), u16_at(engine, 2)) {
                        (u16::MAX, u16::MAX) => None,
                        (class @ (RENDER | COPY), 0) => Some(class),
                        _ => return Err(ENOENT),
                    });
                }
                let names: Vec<&str> = engines.iter().map(|engine| engine.map_or("none", engine_name)).collect();
                note.add(&format!("({})", names.join(", ")));
                self.context(client, id)?.engines = Some(engines);
            }
            0xB => {
                number(true)?;
                self.context(client, id)?.persistent = value != 0;
            }
            // Protected content; firmware that would take it.
            0xD if value == 0 => number(true)?,
            0xD => return Err(ENODEV),
            _ => return Err(EINVAL),
        }
        Ok(())
    }

    // Batches.

    /// EXECBUFFER2: binds the buffers where the program says, runs the
    /// batch, and signals its fences.
    fn execute<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, client: u32, argument: &mut Argument, note: &mut Note) -> Answer {
        let (objects_at, count) = (argument.u64(0), argument.u32(8));
        let (start, len) = (argument.u32(12) as u64, argument.u32(16) as u64);
        let (extra, extra_at) = (argument.u32(28), argument.u64(32));
        let (flags, context_id) = (argument.u64(40), argument.u64(48) as u32);
        if flags & exec::SECURE != 0 {
            return Err(EPERM);
        }
        if flags & !exec::KNOWN != 0 {
            note.add(&format!("flags {:#x} aren't known", flags & !exec::KNOWN));
            return Err(EINVAL);
        }
        let fences = self.batch_fences(host, client, flags, extra, extra_at)?;
        let old_leftovers = argument.u32(20) != 0 || !matches!(argument.u32(24), 0 | u32::MAX);
        if old_leftovers || (start | len) % 8 != 0 || count == 0 || count as usize > MOST_HANDLES {
            return Err(EINVAL);
        }

        // Which engine.
        let context = self.context(client, context_id)?;
        if context.banned {
            return Err(EIO);
        }
        let space = context.space;
        let number = flags & exec::ENGINE;
        // (Each entry of the program's list has state of its own, even two
        // that are the same engine.)
        let (class, engine) = match &context.engines {
            Some(engines) => (engines.get(number as usize).copied().flatten().ok_or(EINVAL)?, number as u16),
            None => match number {
                0 | 1 => (RENDER, 0),
                3 => (COPY, 3),
                _ => return Err(EINVAL),
            },
        };
        let running = context.running.get(&engine).copied();

        // The buffers, each where the program put it.
        let objects = copy_in(host, objects_at, count as usize, OBJECT_BYTES)?;
        let mut placed = Vec::with_capacity(count as usize);
        let mut bytes = 0;
        for object in objects.chunks_exact(OBJECT_BYTES) {
            let (handle, relocations, address, flags) = (u32_at(object, 0), u32_at(object, 4), u64_at(object, 24), u64_at(object, 32));
            let refused = if relocations != 0 {
                "relocations"
            } else if flags & !OBJECT_KNOWN != 0 || flags & (OBJECT_NEEDS_GGTT | OBJECT_PAD_TO_SIZE) != 0 {
                "a flag"
            } else if flags & OBJECT_PINNED == 0 {
                "no address of its own"
            } else {
                ""
            };
            if !refused.is_empty() {
                note.add(&format!("handle {handle} has {refused} ({flags:#x})"));
                return Err(EINVAL);
            }
            let (id, buffer) = self.buffer(client, handle)?;
            bytes += buffer.size;
            placed.push((plain(address).ok_or(EINVAL)?, id));
        }
        let mut ids: Vec<u32> = placed.iter().map(|&(_, id)| id).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(EINVAL);
        }
        let batch = if flags & exec::BATCH_FIRST != 0 { placed[0] } else { placed[placed.len() - 1] };
        let size = self.buffers.get(&batch.1).map_or(0, |buffer| buffer.size);
        if start + len > size || start >= size {
            return Err(EINVAL);
        }
        for &(address, id) in &placed {
            self.bind(hw, host, space, id, address, &placed)?;
        }
        let pml4 = self.spaces.get(&space).ok_or(ENOENT)?.vm.pml4;

        let running = match running {
            Some(running) => running,
            None => {
                let running = hw.context(class, pml4).ok_or(EIO)?;
                self.context(client, context_id)?.running.insert(engine, running);
                running
            }
        };

        note.add(&format!("context {context_id}, {}, {count} buffers of {}, batch at {:#x}", engine_name(class), bytes_text(bytes), batch.0 + start));
        match hw.run(running, batch.0 + start) {
            Ok(did) => note.add(&format!("ran: {did}")),
            Err(why) => {
                // As when Linux finds a batch stuck: the call that gave it
                // had worked, and the context hears of it when it asks.
                note.add(&format!("STUCK: {why}"));
                let context = self.context(client, context_id)?;
                context.stuck += 1;
                context.banned = !context.recoverable || (context.bannable && context.stuck >= 3);
            }
        }
        for (handle, flags, point) in fences {
            if flags & FENCE_SIGNAL != 0 {
                let syncobj = self.syncobj(client, handle)?;
                syncobj.signalled = true;
                syncobj.point = if point == 0 { 0 } else { syncobj.point.max(point) };
            }
        }
        DONE
    }

    /// The fences a batch waits for and signals: each one's handle, which of
    /// the two (or both), and its point on a timeline. Those waited for
    /// must have been signalled: everything before has run.
    fn batch_fences<H: Host<Memory = M>>(&mut self, host: &mut H, client: u32, flags: u64, count: u32, at: u64) -> Result<Vec<(u32, u32, u64)>, Errno> {
        let mut fences = Vec::new();
        let mut add = |host: &mut H, count: u64, at: u64, points: Option<u64>| -> Result<(), Errno> {
            let count = usize::try_from(count).ok().filter(|&count| count <= MOST_HANDLES).ok_or(EINVAL)?;
            let list = copy_in(host, at, count, 8)?;
            let points = match points {
                Some(at) => copy_in(host, at, count, 8)?,
                None => vec![0; count * 8],
            };
            for (fence, point) in list.chunks_exact(8).zip(points.chunks_exact(8)) {
                fences.push((u32_at(fence, 0), u32_at(fence, 4), u64_at(point, 0)));
            }
            Ok(())
        };
        if flags & exec::USE_EXTENSIONS != 0 {
            if count != 0 || flags & exec::FENCE_ARRAY != 0 {
                return Err(EINVAL);
            }
            for extension in extensions(host, at)? {
                if extension.name != 0 {
                    return Err(EINVAL);
                }
                let timeline = copy_in(host, extension.address, 1, 24)?;
                add(host, u64_at(&timeline, 0), u64_at(&timeline, 8), Some(u64_at(&timeline, 16)))?;
            }
        } else if flags & exec::FENCE_ARRAY != 0 {
            add(host, count as u64, at, None)?;
        } else if count != 0 || at != 0 {
            return Err(EINVAL);
        }
        for &(handle, flags, point) in &fences {
            if flags & !(FENCE_WAIT | FENCE_SIGNAL) != 0 {
                return Err(EINVAL);
            }
            let syncobj = self.syncobj(client, handle)?;
            if flags & FENCE_WAIT != 0 && !(syncobj.signalled && syncobj.point >= point) {
                return Err(EINVAL);
            }
        }
        Ok(fences)
    }
}

fn engine_name(class: u16) -> &'static str {
    match class {
        RENDER => "render",
        COPY => "copy",
        _ => "?",
    }
}

fn context_parameter(which: u64) -> String {
    let name = match which {
        0x1 => "BAN_PERIOD",
        0x2 => "NO_ZEROMAP",
        0x3 => "GTT_SIZE",
        0x4 => "NO_ERROR_CAPTURE",
        0x5 => "BANNABLE",
        0x6 => "PRIORITY",
        0x7 => "SSEU",
        0x8 => "RECOVERABLE",
        0x9 => "VM",
        0xA => "ENGINES",
        0xB => "PERSISTENCE",
        0xC => "RINGSIZE",
        0xD => "PROTECTED_CONTENT",
        0xE => "LOW_LATENCY",
        0xF => "CONTEXT_IMAGE",
        _ => return format!("parameter {which:#x}"),
    };
    String::from(name)
}
