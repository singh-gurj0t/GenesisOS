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
}
