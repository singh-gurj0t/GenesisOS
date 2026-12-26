//! Commands an engine runs from its ring (i915's `gt/intel_gpu_commands.h`).
//! Each is one or more dwords; the first says what it is and how many
//! more follow.

use alloc::vec::Vec;

/// Memory-interface commands: bits 28:23 say which.
const fn mi(opcode: u32, length: u32) -> u32 {
    opcode << 23 | length
}

pub const MI_NOOP: u32 = 0;
/// Interrupts the processor, if that's asked for.
pub const MI_USER_INTERRUPT: u32 = mi(0x02, 0);
/// A place where another context may take over.
pub const MI_ARB_CHECK: u32 = mi(0x05, 0);
/// Whether another context may take over from here on.
pub const ARBITRATION_ON: u32 = mi(0x08, 1);
pub const ARBITRATION_OFF: u32 = mi(0x08, 0);
pub const MI_BATCH_BUFFER_END: u32 = mi(0x0A, 0);

/// (Of MI_LOAD_REGISTER_IMM: the engine needn't wait for each write.)
pub const FORCE_POSTED: u32 = 1 << 12;

/// MI_LOAD_REGISTER_IMM of `count` registers, as a context image has them:
/// posted, and with register offsets taken relative to the engine.
pub const fn load_register_immediate(count: u32) -> u32 {
    const RELATIVE: u32 = 1 << 19;
    mi(0x22, 2 * count - 1) | FORCE_POSTED | RELATIVE
}

/// Stores `value` at GGTT address `address` (which must be 4-byte aligned).
pub fn store(address: u32, value: u32) -> [u32; 4] {
    const USE_GGTT: u32 = 1 << 22;
    [mi(0x20, 2) | USE_GGTT, address, 0, value]
}

/// Waits for everything before it to reach memory, then stores `value` at
/// GGTT address `address` (8-byte aligned, and bit 5 clear, as i915 says).
pub fn flush_then_store(address: u32, value: u32) -> [u32; 4] {
    const STORE_DWORD: u32 = 1 << 14;
    const USE_GGTT: u32 = 1 << 2;
    debug_assert!(address % 8 == 0 && address & 1 << 5 == 0);
    [mi(0x26, 2) | STORE_DWORD, address | USE_GGTT, 0, value]
}

/// Whether the engine reads commands ahead of those it runs (i915's
/// `preparser_disable`): not across an invalidation, or it would have old
/// ones.
pub const fn read_ahead(on: bool) -> u32 {
    MI_ARB_CHECK | 1 << 8 | !on as u32
}

/// Sets `registers`, each by its offset in BAR0.
pub fn load_registers(registers: &[(u32, u32)]) -> Vec<u32> {
    let mut commands = Vec::from([mi(0x22, 2 * registers.len() as u32 - 1)]);
    for &(register, value) in registers {
        commands.extend([register, value]);
    }
    commands
}

// Registers named by their offset from the engine's.
const TO_ENGINES: u32 = 1 << 19;
const FROM_ENGINES: u32 = 1 << 18;

/// Loads the engine's register at `register` (from its base) from GGTT
/// address `address`.
pub fn load_register_from(register: u32, address: u32) -> [u32; 4] {
    const USE_GGTT: u32 = 1 << 22;
    [mi(0x29, 2) | USE_GGTT | TO_ENGINES, register, address, 0]
}

/// Copies the engine's register `from` to its register `to`.
pub fn copy_register(from: u32, to: u32) -> [u32; 3] {
    [mi(0x2A, 1) | FROM_ENGINES | TO_ENGINES, from, to]
}

/// Has the engine drop what it holds of the compression tables, by its
/// register `register` for that, and waits till it has
/// (`gen12_emit_aux_table_inv`).
pub fn invalidate_aux(register: u32) -> [u32; 8] {
    const REMAPPED: u32 = 1 << 17;
    const REGISTER_POLL: u32 = 1 << 16 | 1 << 15;
    const EQUAL: u32 = 4 << 12;
    [mi(0x22, 1) | REMAPPED, register, 1, mi(0x1C, 3) | REGISTER_POLL | EQUAL, 0, register, 0, 0]
}

/// Runs the batch at `address`, in the context's page tables, and then
/// goes on here.
pub fn start_batch(address: u64) -> [u32; 3] {
    const IN_PAGE_TABLES: u32 = 1 << 8;
    [mi(0x31, 1) | IN_PAGE_TABLES, address as u32, (address >> 32) as u32]
}

/// The blitter's flush, and nothing more.
pub fn flush() -> [u32; 4] {
    [mi(0x26, 2), 0, 0, 0]
}

/// The blitter's flush, which also drops the translations and the
/// compression tables it holds. It must store something: into the
/// context's own status page, where nothing reads it.
pub fn flush_and_invalidate() -> [u32; 4] {
    const STORE_DWORD: u32 = 1 << 14;
    const INTO_STATUS_PAGE: u32 = 1 << 21;
    const INVALIDATE_TLB: u32 = 1 << 18;
    const FLUSH_AUX: u32 = 1 << 16;
    [mi(0x26, 2) | STORE_DWORD | INTO_STATUS_PAGE | INVALIDATE_TLB | FLUSH_AUX, STATUS_PAGE_SCRATCH, 0, 0]
}

// PIPE_CONTROL: the render engine's flushes, and stores in step with them.

/// Where in the context's own status page a store that's only there
/// because there must be one goes (LRC_PPHWSP_SCRATCH_ADDR).
pub const STATUS_PAGE_SCRATCH: u32 = 0x34 * 4;
pub const PIPE_CONTROL: u32 = 3 << 29 | 3 << 27 | 2 << 24 | (6 - 2);
/// (In the first dword.)
pub const FLUSH_HDC_PIPELINE: u32 = 1 << 9;
pub const FLUSH_DEPTH: u32 = 1 << 0;
pub const INVALIDATE_STATE: u32 = 1 << 2;
pub const INVALIDATE_CONSTANTS: u32 = 1 << 3;
pub const INVALIDATE_VERTICES: u32 = 1 << 4;
pub const FLUSH_DATA: u32 = 1 << 5;
pub const FLUSH_ENABLE: u32 = 1 << 7;
pub const INVALIDATE_TEXTURES: u32 = 1 << 10;
pub const INVALIDATE_INSTRUCTIONS: u32 = 1 << 11;
pub const FLUSH_RENDER_TARGETS: u32 = 1 << 12;
pub const STALL_DEPTH: u32 = 1 << 13;
pub const STORE_QWORD: u32 = 1 << 14;
pub const INVALIDATE_TLB: u32 = 1 << 18;
pub const STALL: u32 = 1 << 20;
pub const STORE_IN_STATUS_PAGE: u32 = 1 << 21;
pub const STORE_IN_GGTT: u32 = 1 << 24;
pub const FLUSH_L3: u32 = 1 << 27;
pub const FLUSH_TILES: u32 = 1 << 28;
pub const INVALIDATE_COMMANDS: u32 = 1 << 29;

/// Everything drawn, out of the render engine's caches.
pub const FLUSH_ALL: u32 = FLUSH_TILES | FLUSH_RENDER_TARGETS | FLUSH_DEPTH | FLUSH_DATA | FLUSH_ENABLE | FLUSH_L3 | STALL
    // Wa_1409600907.
    | STALL_DEPTH;
/// Everything it may hold an old copy of.
pub const INVALIDATE_ALL: u32 = INVALIDATE_COMMANDS
    | INVALIDATE_TLB
    | INVALIDATE_INSTRUCTIONS
    | INVALIDATE_TEXTURES
    | INVALIDATE_VERTICES
    | INVALIDATE_CONSTANTS
    | INVALIDATE_STATE
    | STALL;

/// Before a batch (`gen12_emit_flush_rcs`): what's drawn goes to memory (the
/// L3 isn't written out for this), then every cache of what memory held goes,
/// translations too.
pub fn render_invalidate() -> Vec<u32> {
    let mut commands = Vec::from([PIPE_CONTROL | FLUSH_HDC_PIPELINE, FLUSH_ALL & !FLUSH_L3 | STORE_IN_STATUS_PAGE | STORE_QWORD, STATUS_PAGE_SCRATCH, 0, 0, 0]);
    commands.push(read_ahead(false));
    commands.extend([PIPE_CONTROL, INVALIDATE_ALL | STORE_IN_STATUS_PAGE | STORE_QWORD, STATUS_PAGE_SCRATCH, 0, 0, 0]);
    commands.extend(invalidate_aux(crate::regs::RENDER_AUX_INVALIDATE));
    commands.push(read_ahead(true));
    commands
}

/// After a batch (`gen12_emit_fini_breadcrumb_rcs`): what it drew goes to
/// memory, and only then `value` to GGTT address `address` (8-byte
/// aligned).
pub fn render_flush_then_store(address: u32, value: u32) -> [u32; 12] {
    debug_assert!(address % 8 == 0);
    [
        PIPE_CONTROL | FLUSH_HDC_PIPELINE,
        FLUSH_ALL | INVALIDATE_TLB,
        0,
        0,
        0,
        0,
        PIPE_CONTROL,
        FLUSH_ENABLE | STALL | STORE_IN_GGTT | STORE_QWORD,
        address,
        0,
        value,
        0,
    ]
}

/// MI_STORE_DATA_IMM as a program's batch has it: to an address in its own
/// page tables (below 4 GiB).
pub fn store_for_program(address: u32, value: u32) -> [u32; 4] {
    [mi(0x20, 2), address, 0, value]
}

/// MI_STORE_REGISTER_MEM, the same way.
pub fn store_register(register: u32, address: u32) -> [u32; 4] {
    [mi(0x24, 2), register, address, 0]
}

/// A batch that never ends: MI_SEMAPHORE_WAIT, looking again and again
/// whether the zero at `address` in the program's page tables is 1.
pub fn wait_for_good(address: u32) -> [u32; 5] {
    const POLL: u32 = 1 << 15;
    const UNTIL_EQUAL: u32 = 4 << 12;
    [mi(0x1C, 2) | POLL | UNTIL_EQUAL, 1, address, 0, MI_BATCH_BUFFER_END]
}

/// The blitter's XY_COLOR_BLT: fills the rectangle from (`x1`, `y1`) up to
/// (but not including) (`x2`, `y2`) with `color`, in 32-bit pixels at
/// `address` (in the context's page tables), `pitch` bytes a row.
pub fn color_fill(address: u64, pitch: u32, (x1, y1): (u32, u32), (x2, y2): (u32, u32), color: u32) -> [u32; 7] {
    const BLITTER: u32 = 2 << 29;
    const XY_COLOR_BLT: u32 = 0x50 << 22;
    const WRITE_RGBA: u32 = 3 << 20;
    const DEPTH_32: u32 = 3 << 24;
    const ROP_COLOR_COPY: u32 = 0xF0 << 16;
    [
        BLITTER | XY_COLOR_BLT | WRITE_RGBA | (7 - 2),
        DEPTH_32 | ROP_COLOR_COPY | pitch,
        y1 << 16 | x1,
        y2 << 16 | x2,
        address as u32,
        (address >> 32) as u32,
        color,
    ]
}

/// The blitter's XY_FAST_COPY_BLT: copies a rectangle of 32-bit pixels, up
/// to but not including (`x2`, `y2`), from the picture at `from` to the
/// same place in the one at `to` (both in the context's page tables, both
/// `pitch` bytes a row). Rows must start at multiples of 16 bytes.
pub fn copy(from: u64, to: u64, pitch: u32, (x1, y1): (u32, u32), (x2, y2): (u32, u32)) -> [u32; COPY_LENGTH] {
    const XY_FAST_COPY_BLT: u32 = 2 << 29 | 0x42 << 22;
    const DEPTH_32: u32 = 3 << 24;
    [
        XY_FAST_COPY_BLT | (COPY_LENGTH as u32 - 2),
        DEPTH_32 | pitch,
        y1 << 16 | x1,
        y2 << 16 | x2,
        to as u32,
        (to >> 32) as u32,
        y1 << 16 | x1,
        pitch,
        from as u32,
        (from >> 32) as u32,
    ]
}

pub const COPY_LENGTH: usize = 10;

/// A command as the simulated chip goes over it: what it's called, and how
/// many dwords it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    pub length: u32,
}

/// Which command `head` starts, by the bits every command has: its client
/// (31:29), then an opcode, and the length less two in the lowest bits.
/// `None` if no command starts like that.
pub fn decode(head: u32) -> Option<Command> {
    let command = |name, length| Some(Command { name, length });
    match head >> 29 {
        0 => {
            let opcode = head >> 23 & 0x3F;
            let name = match opcode {
                0x00 => "MI_NOOP",
                0x01 => "MI_SET_PREDICATE",
                0x02 => "MI_USER_INTERRUPT",
                0x05 => "MI_ARB_CHECK",
                0x08 => "MI_ARB_ON_OFF",
                0x0A => "MI_BATCH_BUFFER_END",
                0x0C => "MI_PREDICATE",
                0x0D => "MI_TOPOLOGY_FILTER",
                0x0E => "MI_SET_APPID",
                0x1A => "MI_MATH",
                0x1B => "MI_SEMAPHORE_SIGNAL",
                0x1C => "MI_SEMAPHORE_WAIT",
                0x20 => "MI_STORE_DATA_IMM",
                0x22 => "MI_LOAD_REGISTER_IMM",
                0x24 => "MI_STORE_REGISTER_MEM",
                0x26 => "MI_FLUSH_DW",
                0x28 => "MI_REPORT_PERF_COUNT",
                0x29 => "MI_LOAD_REGISTER_MEM",
                0x2A => "MI_LOAD_REGISTER_REG",
                0x2E => "MI_COPY_MEM_MEM",
                0x2F => "MI_ATOMIC",
                0x31 => "MI_BATCH_BUFFER_START",
                0x36 => "MI_CONDITIONAL_BATCH_BUFFER_END",
                _ => return None,
            };
            let length = match opcode {
                0x00..=0x0F => 1,
                0x20 => (head & 0x3FF) + 2,
                0x26 => (head & 0x3F) + 2,
                _ => (head & 0xFF) + 2,
            };
            command(name, length)
        }
        2 => command("2D", (head & 0xFF) + 2),
        3 => {
            let (pipeline, opcode) = (head >> 27 & 3, head >> 24 & 7);
            let name = match head >> 16 {
                0x6101 => "STATE_BASE_ADDRESS",
                0x6904 => "PIPELINE_SELECT",
                0x7105 => "GPGPU_WALKER",
                0x7A00 => "PIPE_CONTROL",
                0x7B00 => "3DPRIMITIVE",
                _ => match pipeline {
                    2 => "MEDIA state",
                    3 => "3DSTATE",
                    _ => "common state",
                },
            };
            match (pipeline, opcode) {
                (1, 0..2) => command(name, 1),
                // 3DSTATE_VF_STATISTICS is the one without a length.
                (3, _) if head >> 16 == 0x780B => command(name, 1),
                (2, 1 | 2) => command(name, (head & 0xFFFF) + 2),
                (0, 0..2) | (2, 0) | (3, 0..4) => command(name, (head & 0xFF) + 2),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(MI_BATCH_BUFFER_END, 0x0500_0000);
        assert_eq!(store(0x1000, 7), [0x1040_0002, 0x1000, 0, 7]);
        assert_eq!(flush_then_store(0x2008, 2), [0x1300_4002, 0x200C, 0, 2]);
        assert_eq!(store_for_program(0x1000, 7), [0x1000_0002, 0x1000, 0, 7]);
        assert_eq!(store_register(0x2600, 0x1000), [0x1200_0002, 0x2600, 0x1000, 0]);
        assert_eq!(wait_for_good(0x1000), [0x0E00_C002, 1, 0x1000, 0, MI_BATCH_BUFFER_END]);
        let fill = color_fill(0x1_0010_0000, 256, (0, 0), (64, 64), 0xFF33_6699);
        assert_eq!(fill, [0x5430_0005, 0x03F0_0100, 0, 0x0040_0040, 0x0010_0000, 1, 0xFF33_6699]);
        // As i915's emit_copy.
        let copy = copy(0x1_0010_0000, 0x20_0000, 4096, (16, 2), (32, 5));
        assert_eq!(copy, [0x5080_0008, 0x0300_1000, 0x0002_0010, 0x0005_0020, 0x20_0000, 0, 0x0002_0010, 4096, 0x0010_0000, 1]);
    }

    #[test]
    fn render_encodings() {
        // As i915's macros come out.
        assert_eq!(start_batch(0x1_0020_0000), [0x1880_0101, 0x20_0000, 1]);
        assert_eq!((read_ahead(false), read_ahead(true)), (0x0280_0101, 0x0280_0100));
        assert_eq!(render_flush_then_store(0x3000, 9), [0x7A00_0204, 0x1814_30A1, 0, 0, 0, 0, 0x7A00_0004, 0x0110_4080, 0x3000, 0, 9, 0]);
        assert_eq!(render_invalidate()[7..9], [0x7A00_0004, 0x2034_4C1C]);
        assert_eq!(flush_and_invalidate(), [0x1325_4002, 0xD0, 0, 0]);
        assert_eq!(invalidate_aux(0x4208), [0x1102_0001, 0x4208, 1, 0x0E01_C003, 0, 0x4208, 0, 0]);
        assert_eq!(load_register_from(0x600, 0x5000), [0x14C8_0002, 0x600, 0x5000, 0]);
        assert_eq!(copy_register(0x600, 0x3A8), [0x150C_0001, 0x600, 0x3A8]);
        assert_eq!(load_registers(&[(0x20E0, 1), (0x20EC, 2)]), [0x1100_0003, 0x20E0, 1, 0x20EC, 2]);
    }

    #[test]
    fn lengths() {
        let length = |head| decode(head).map(|command| command.length);
        assert_eq!(decode(MI_BATCH_BUFFER_END), Some(Command { name: "MI_BATCH_BUFFER_END", length: 1 }));
        // The encoders and the decoder agree.
        assert_eq!(length(store(0x1000, 7)[0]), Some(4));
        assert_eq!(length(flush_then_store(0x2008, 2)[0]), Some(4));
        assert_eq!(length(color_fill(0, 256, (0, 0), (1, 1), 0)[0]), Some(7));
        assert_eq!(length(load_register_immediate(3)), Some(7));
        // PIPE_CONTROL and 3DPRIMITIVE, as i915 and the manuals have them.
        assert_eq!(decode(0x7A00_0004), Some(Command { name: "PIPE_CONTROL", length: 6 }));
        assert_eq!(decode(0x7B00_0005), Some(Command { name: "3DPRIMITIVE", length: 7 }));
        assert_eq!(decode(0x6904_0300), Some(Command { name: "PIPELINE_SELECT", length: 1 }));
        // What isn't a command.
        assert_eq!(decode(0xFFFF_FFFF), None);
        assert_eq!(decode(0x2000_0000), None);
    }
}
