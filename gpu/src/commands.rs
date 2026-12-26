//! Commands an engine runs from its ring (i915's `gt/intel_gpu_commands.h`).
//! Each is one or more dwords; the first says what it is and how many
//! more follow.

/// Memory-interface commands: bits 28:23 say which.
const fn mi(opcode: u32, length: u32) -> u32 {
    opcode << 23 | length
}

pub const MI_NOOP: u32 = 0;
pub const MI_BATCH_BUFFER_END: u32 = mi(0x0A, 0);

/// MI_LOAD_REGISTER_IMM of `count` registers, as a context image has them:
/// posted, and with register offsets taken relative to the engine.
pub const fn load_register_immediate(count: u32) -> u32 {
    const FORCE_POSTED: u32 = 1 << 12;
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
        let fill = color_fill(0x1_0010_0000, 256, (0, 0), (64, 64), 0xFF33_6699);
        assert_eq!(fill, [0x5430_0005, 0x03F0_0100, 0, 0x0040_0040, 0x0010_0000, 1, 0xFF33_6699]);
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
