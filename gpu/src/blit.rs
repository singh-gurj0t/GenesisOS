//! Stage 2: running a ring on the blitter (BCS0) through execlists, and
//! checking what it drew. The driver gives the blitter a few pages of
//! memory: its status page, a context image, a ring and a scratch page
//! (all in unused GGTT entries), and page tables mapping a 64 x 64 test
//! picture. The ring holds MI_NOOPs, a store (to show it started), an
//! XY_COLOR_BLT filling the picture, and a flush followed by a store (to
//! show the picture reached memory). Every wait has a time-out; if the
//! blitter doesn't finish, its ring is stopped and the blitter alone is
//! reset, as i915 resets an engine (`gt/intel_reset.c`).
//!
//! The pages stay the blitter's until the computer restarts: once told
//! where its status page is, the engine may write there.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::commands::{self, MI_NOOP};
use crate::context::{self, Ring, Status};
use crate::ggtt::PAGE;
use crate::regs::*;
use crate::{Hardware, forcewake, ggtt, ppgtt};

// The pages, in order.
const STATUS: u64 = 0;
const CONTEXT: u64 = 1;
const RING: u64 = CONTEXT + context::PAGES as u64;
const SCRATCH: u64 = RING + 1;
/// The pages so far go in the GGTT.
const GGTT_PAGES: u32 = SCRATCH as u32 + 1;
/// PML4, PDP, PD, PT.
const TABLES: u64 = SCRATCH + 1;
const PICTURE: u64 = TABLES + 4;
pub const PAGES: usize = PICTURE as usize + 4;

const RING_SIZE: u32 = 4096;
/// The test picture: 64 x 64 pixels of 32 bits, at this address in the
/// context's page tables (uncached).
const PICTURE_ADDRESS: u64 = 0x10_0000;
const WIDTH: u32 = 64;
const HEIGHT: u32 = 64;
const COLOR: u32 = 0xFF33_6699;
const POISON: u32 = 0xDEAD_BEEF;
/// Where in the scratch page the ring leaves its marks.
const STARTED: u32 = 0x0;
const FINISHED: u32 = 0x8;
const CONTEXT_ID: u32 = 1;
/// How long the ring may take (it takes microseconds).
const TIMEOUT_US: u64 = 500_000;

/// The pages and GGTT entries the blitter has, kept between runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    /// The first page's physical address.
    pub memory: u64,
    /// Its GGTT address.
    pub ggtt: u32,
}

impl Setup {
    fn page(&self, n: u64) -> u64 {
        self.memory + n * PAGE
    }

    fn gpu(&self, n: u64) -> u32 {
        self.ggtt + (n * PAGE) as u32
    }
}

/// Where in the GGTT the driver may look for room: from GPU address `from`
/// (above the aperture and what the firmware uses) up to `size`.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    pub from: u64,
    pub size: u64,
}

pub struct Outcome {
    pub lines: Vec<String>,
    /// Whether every pixel came out right.
    pub drew: bool,
    pub setup: Option<Setup>,
}

fn reg(offset: u32) -> u32 {
    BLITTER_BASE + offset
}

fn write64(hw: &mut impl Hardware, address: u64, value: u64) {
    hw.write_memory(address, value as u32);
    hw.write_memory(address + 4, (value >> 32) as u32);
}

fn fill(hw: &mut impl Hardware, address: u64, bytes: u64, value: u32) {
    for offset in (0..bytes).step_by(4) {
        hw.write_memory(address + offset, value);
    }
}

/// Runs the test on the blitter. `setup` is what an earlier run left.
pub fn run(hw: &mut impl Hardware, room: Room, setup: Option<Setup>) -> Outcome {
    let mut lines = Vec::new();
    if let Err((domain, problem)) = forcewake::get_render_and_gt(hw) {
        lines.push(format!("Forcewake: the {} domain didn't wake: {}", domain.name(), problem.text()));
        return Outcome { lines, drew: false, setup };
    }
    lines.push(format!("Blitter before: {}", engine_state(hw)));
    let setup = match setup.or_else(|| give_pages(hw, room, &mut lines)) {
        Some(setup) => setup,
        None => {
            forcewake::put_render_and_gt(hw);
            return Outcome { lines, drew: false, setup: None };
        }
    };
    set_pat(hw, &mut lines);
    let tail = write_pages(hw, &setup);
    start_engine(hw, &setup, &mut lines);

    let descriptor = context::descriptor(setup.gpu(CONTEXT), CONTEXT_ID, COPY_ENGINE_CLASS, 0);
    // Port 1 empty, then port 0, then load the queue.
    hw.write(reg(RING_EXECLIST_SQ + 8), 0);
    hw.write(reg(RING_EXECLIST_SQ + 12), 0);
    hw.write(reg(RING_EXECLIST_SQ), descriptor as u32);
    hw.write(reg(RING_EXECLIST_SQ + 4), (descriptor >> 32) as u32);
    hw.write(reg(RING_EXECLIST_CONTROL), EXECLIST_LOAD);
    let start = hw.micros();
    let scratch = setup.page(SCRATCH);
    let finished = loop {
        hw.flush(scratch, 64);
        if hw.read_memory(scratch + FINISHED as u64) == 2 {
            break true;
        }
        if hw.micros() - start > TIMEOUT_US {
            break false;
        }
        hw.delay(5);
    };
    let took = hw.micros() - start;

    let drew = if finished {
        // The engine's last word comes just after: the context finished.
        let until = hw.micros() + 50_000;
        while !statuses(hw, &setup).iter().any(|s| s.away == Some(CONTEXT_ID)) && hw.micros() < until {
            hw.delay(10);
        }
        lines.push(format!("The blitter ran its ring ({} bytes: MI_NOOPs, a store, XY_COLOR_BLT, a flush and a store) in {took} us", tail));
        let drew = check_picture(hw, &setup, &mut lines);
        lines.push(format!("Its status: {}", status_text(hw, &setup)));
        lines.push(format!("Blitter after: {}", engine_state(hw)));
        drew
    } else {
        hw.flush(scratch, 64);
        let started = hw.read_memory(scratch + STARTED as u64) == 1;
        lines.push(format!(
            "The blitter didn't finish within {} ms ({})",
            TIMEOUT_US / 1000,
            if started { "its first store ran" } else { "nothing in the ring ran" }
        ));
        lines.push(format!("Its registers: {}", engine_state(hw)));
        lines.push(format!("Its status: {}", status_text(hw, &setup)));
        stop_and_reset(hw, &mut lines);
        false
    };
    forcewake::put_render_and_gt(hw);
    Outcome { lines, drew, setup: Some(setup) }
}

/// Gives the blitter memory, and GGTT entries for the pages it reaches
/// that way, checked to be unused first and read back after.
fn give_pages(hw: &mut impl Hardware, room: Room, lines: &mut Vec<String>) -> Option<Setup> {
    let Some(memory) = hw.allocate(PAGES) else {
        lines.push(format!("Couldn't get {} KiB of memory for it", PAGES * 4));
        return None;
    };
    let Some(first) = ggtt::find_unused(hw, room.from, room.size, GGTT_PAGES) else {
        lines.push(format!("No unused GGTT entries between {} MiB and {} MiB", room.from >> 20, room.size >> 20));
        return None;
    };
    let before = hw.read_ggtt(first);
    for page in 0..GGTT_PAGES {
        hw.write_ggtt(first + page, ggtt::entry(memory + page as u64 * PAGE));
    }
    for page in 0..GGTT_PAGES {
        let value = hw.read_ggtt(first + page);
        if value != ggtt::entry(memory + page as u64 * PAGE) {
            for page in 0..GGTT_PAGES {
                hw.write_ggtt(first + page, before);
            }
            lines.push(format!("GGTT entry {} read back {value:#x}; put them back as they were", first + page));
            return None;
        }
    }
    let setup = Setup { memory, ggtt: first * PAGE as u32 };
    lines.push(format!(
        "Gave it {} KiB at {memory:#x}, {} pages of it at GGTT {:#x} (the entries read {before:#x} before)",
        PAGES * 4,
        GGTT_PAGES,
        setup.ggtt
    ));
    Some(setup)
}

/// Sets the PAT (what each cache setting in a PPGTT entry means) as i915
/// does, if it isn't already.
fn set_pat(hw: &mut impl Hardware, lines: &mut Vec<String>) {
    let before: Vec<u32> = (0..8).map(|n| hw.read(pat_index(n))).collect();
    if before != ppgtt::PAT {
        for (n, &value) in ppgtt::PAT.iter().enumerate() {
            hw.write(pat_index(n as u32), value);
        }
        lines.push(format!("Set the PAT as i915 does (it was {before:x?})"));
    }
}

/// Writes the status page, page tables, picture, ring and context image,
/// and flushes them to memory. Returns the ring's length.
fn write_pages(hw: &mut impl Hardware, setup: &Setup) -> u32 {
    for page in 0..PAGES as u64 {
        fill(hw, setup.page(page), PAGE, 0);
    }
    // The status page: no context status yet, the last entry written the
    // twelfth (so the next is the first).
    let status = setup.page(STATUS);
    fill(hw, status + STATUS_PAGE_CSB as u64 * 4, CSB_ENTRIES as u64 * 8, u32::MAX);
    hw.write_memory(status + STATUS_PAGE_CSB_WRITE as u64 * 4, CSB_ENTRIES - 1);

    // The picture's page tables.
    let [pml4, pdp, pd, pt] = [0, 1, 2, 3].map(|n| setup.page(TABLES + n));
    let [i4, i3, i2, i1] = ppgtt::indices(PICTURE_ADDRESS);
    write64(hw, pml4 + i4 as u64 * 8, ppgtt::table_entry(pdp));
    write64(hw, pdp + i3 as u64 * 8, ppgtt::table_entry(pd));
    write64(hw, pd + i2 as u64 * 8, ppgtt::table_entry(pt));
    for n in 0..4 {
        write64(hw, pt + (i1 + n) as u64 * 8, ppgtt::page_entry(setup.page(PICTURE + n as u64), ppgtt::UNCACHED));
    }
    fill(hw, setup.page(PICTURE), 4 * PAGE, POISON);

    // The ring.
    let mut ring = Vec::from([MI_NOOP, MI_NOOP]);
    ring.extend(commands::store(setup.gpu(SCRATCH) + STARTED, 1));
    ring.extend(commands::color_fill(PICTURE_ADDRESS, WIDTH * 4, (0, 0), (WIDTH, HEIGHT), COLOR));
    ring.extend(commands::flush_then_store(setup.gpu(SCRATCH) + FINISHED, 2));
    // The tail must be a multiple of 8 bytes.
    if ring.len() % 2 != 0 {
        ring.push(MI_NOOP);
    }
    for (n, &dword) in ring.iter().enumerate() {
        hw.write_memory(setup.page(RING) + n as u64 * 4, dword);
    }
    let tail = ring.len() as u32 * 4;

    // The context.
    let ring = Ring { start: setup.gpu(RING), size: RING_SIZE, head: 0, tail };
    let state = context::copy_engine_state(BLITTER_BASE, ring, pml4);
    for (n, &dword) in state.iter().enumerate() {
        hw.write_memory(setup.page(CONTEXT + context::STATE_PAGE as u64) + n as u64 * 4, dword);
    }
    hw.flush(setup.memory, PAGES * PAGE as usize);
    tail
}

/// Turns execlists on for the blitter, as i915's `enable_execlists`.
fn start_engine(hw: &mut impl Hardware, setup: &Setup, lines: &mut Vec<String>) {
    hw.write(reg(RING_HWSTAM), u32::MAX);
    hw.write(reg(RING_MODE), masked_enable(DISABLE_LEGACY_MODE));
    hw.write(reg(RING_MI_MODE), masked_disable(STOP_RING));
    hw.write(reg(RING_HWS_PGA), setup.gpu(STATUS));
    let status_page = hw.read(reg(RING_HWS_PGA));
    // No error interrupts (Genesis waits by polling); clear old errors.
    hw.write(reg(RING_EMR), u32::MAX);
    hw.write(reg(RING_EIR), u32::MAX);
    let errors = hw.read(reg(RING_ESR));
    let last = CSB_ENTRIES - 1;
    hw.write(reg(RING_CSB_POINTERS), 0xFFFF << 16 | last << 8 | last);
    let mut line = format!("Execlists on for the blitter, its status page at GGTT {status_page:#x}");
    if errors != 0 {
        line += &format!("; its error status still says {errors:#x}");
    }
    lines.push(line);
}

fn engine_state(hw: &mut impl Hardware) -> String {
    let [head, tail, acthd, ipehr, ipeir, instdone, esr, eir, status_high, status_low, mi_mode, mode] = [
        RING_HEAD,
        RING_TAIL,
        RING_ACTHD,
        RING_IPEHR,
        RING_IPEIR,
        RING_INSTDONE,
        RING_ESR,
        RING_EIR,
        RING_EXECLIST_STATUS_HI,
        RING_EXECLIST_STATUS_LO,
        RING_MI_MODE,
        RING_MODE,
    ]
    .map(|offset| hw.read(reg(offset)));
    let fault = hw.read(RING_FAULT);
    format!(
        "head {head:#x}, tail {tail:#x}, ACTHD {acthd:#x}, IPEHR {ipehr:#x}, IPEIR {ipeir:#x}, INSTDONE {instdone:#x}, ESR {esr:#x}, EIR {eir:#x}, \
         execlist status {status_high:#x}:{status_low:#x}, MI_MODE {mi_mode:#x}, RING_MODE {mode:#x}, fault {fault:#x}"
    )
}

/// The context status entries the engine has copied to its status page.
fn statuses(hw: &mut impl Hardware, setup: &Setup) -> Vec<Status> {
    let status = setup.page(STATUS);
    hw.flush(status, 0x100);
    (0..CSB_ENTRIES as u64)
        .filter_map(|n| {
            let at = status + (STATUS_PAGE_CSB as u64 + 2 * n) * 4;
            let (low, high) = (hw.read_memory(at), hw.read_memory(at + 4));
            (low != u32::MAX || high != u32::MAX).then(|| Status::decode(low, high))
        })
        .collect()
}

fn status_text(hw: &mut impl Hardware, setup: &Setup) -> String {
    let list = statuses(hw, setup);
    if list.is_empty() {
        return String::from("none written");
    }
    list.iter().map(Status::text).collect::<Vec<_>>().join("; ")
}

/// Whether every pixel of the picture is the colour.
fn check_picture(hw: &mut impl Hardware, setup: &Setup, lines: &mut Vec<String>) -> bool {
    let picture = setup.page(PICTURE);
    hw.flush(picture, (WIDTH * HEIGHT * 4) as usize);
    let (mut right, mut first_wrong) = (0, None);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let pixel = hw.read_memory(picture + ((y * WIDTH + x) * 4) as u64);
            if pixel == COLOR {
                right += 1;
            } else if first_wrong.is_none() {
                first_wrong = Some((x, y, pixel));
            }
        }
    }
    match first_wrong {
        None => lines.push(format!("All {right} pixels of the 64 x 64 test picture are {COLOR:#010x}: the blitter drew it")),
        Some((x, y, pixel)) => lines.push(format!(
            "{right} of {} pixels are {COLOR:#010x}; the first that isn't, at ({x}, {y}), is {pixel:#010x}{}",
            WIDTH * HEIGHT,
            if pixel == POISON { " (untouched)" } else { "" }
        )),
    }
    first_wrong.is_none()
}

/// Stops the blitter's ring and resets the blitter alone: i915's
/// `intel_engine_stop_cs`, `gen8_engine_reset_prepare` and
/// `gen6_hw_domain_reset`, each wait with its time-out.
fn stop_and_reset(hw: &mut impl Hardware, lines: &mut Vec<String>) {
    hw.write(reg(RING_MI_MODE), masked_enable(STOP_RING));
    let (_, stopped) = hw.wait(reg(RING_MI_MODE), 100_000, |mode| mode & MODE_IDLE != 0);
    let control = hw.read(reg(RING_RESET_CTL));
    let ready = if control & RESET_CATASTROPHIC != 0 {
        hw.write(reg(RING_RESET_CTL), masked_enable(RESET_CATASTROPHIC));
        hw.wait(reg(RING_RESET_CTL), 700, |c| c & RESET_CATASTROPHIC == 0).1
    } else if control & RESET_READY == 0 {
        hw.write(reg(RING_RESET_CTL), masked_enable(RESET_REQUEST));
        hw.wait(reg(RING_RESET_CTL), 700, |c| c & RESET_READY != 0).1
    } else {
        true
    };
    // Twice, as i915 does before Meteor Lake.
    let mut reset = true;
    for _ in 0..2 {
        hw.write(GDRST, GDRST_BLITTER);
        if !hw.wait(GDRST, 2000, |value| value & GDRST_BLITTER == 0).1 {
            reset = false;
            break;
        }
    }
    hw.delay(50);
    hw.write(reg(RING_RESET_CTL), masked_disable(RESET_REQUEST));
    lines.push(format!(
        "Way out: the ring {}, the blitter {} for a reset, and {}",
        if stopped { "stopped" } else { "didn't stop within 100 ms" },
        if ready { "was ready" } else { "wasn't ready within 700 us (reset anyway)" },
        if reset {
            "the reset finished: the blitter is as it was at power-on"
        } else {
            "the reset didn't finish within 2 ms: restart the computer before trying the GPU again"
        }
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Sim;

    const ROOM: Room = Room { from: 512 << 20, size: 4 << 30 };

    #[test]
    fn draws_the_picture() {
        let mut sim = Sim::new();
        let firmware: Vec<u64> = (0..16).map(|n| sim.read_ggtt(n)).collect();
        let outcome = run(&mut sim, ROOM, None);
        let text = outcome.lines.join("\n");
        eprintln!("{text}");
        assert!(outcome.drew, "{text}");
        assert!(sim.ram.errors.is_empty(), "{:?}", sim.ram.errors);
        assert!(sim.errors.is_empty(), "{:?}", sim.errors);
        assert!(text.contains("All 4096 pixels"), "{text}");
        assert!(text.contains("context 1 to idle (it finished its ring)"), "{text}");
        let setup = outcome.setup.unwrap();
        assert_eq!(setup.ggtt, 512 << 20);
        // The firmware's entries weren't touched; forcewake was let go.
        assert_eq!(firmware, (0..16).map(|n| sim.read_ggtt(n)).collect::<Vec<_>>());
        assert_eq!(sim.read(FORCEWAKE_GT) & FORCEWAKE_KERNEL, 0);
        // A second run uses the same pages.
        let again = run(&mut sim, ROOM, Some(setup));
        assert!(again.drew, "{}", again.lines.join("\n"));
        assert_eq!(again.setup, Some(setup));
        assert_eq!(sim.runs, 2);
    }

    #[test]
    fn skips_ggtt_entries_in_use() {
        let mut sim = Sim::new();
        for n in 0..8 {
            sim.write_ggtt((512 << 8) + n, ggtt::entry(0x9000_0000 + n as u64 * PAGE));
        }
        let outcome = run(&mut sim, ROOM, None);
        assert!(outcome.drew);
        assert_eq!(outcome.setup.unwrap().ggtt, 513 << 20);
    }

    #[test]
    fn a_blitter_that_never_finishes_is_reset() {
        let mut sim = Sim::new();
        sim.hang = true;
        let start = sim.micros();
        let outcome = run(&mut sim, ROOM, None);
        let text = outcome.lines.join("\n");
        assert!(!outcome.drew);
        assert!(text.contains("didn't finish within 500 ms (nothing in the ring ran)"), "{text}");
        assert!(text.contains("the reset finished"), "{text}");
        assert_eq!(sim.resets, 2);
        assert!(sim.micros() - start < 1_000_000);
        assert_eq!(sim.read(FORCEWAKE_GT) & FORCEWAKE_KERNEL, 0);
    }

    #[test]
    fn a_bad_command_stops_the_blitter() {
        let mut sim = Sim::new();
        sim.reject_blits = true;
        let outcome = run(&mut sim, ROOM, None);
        let text = outcome.lines.join("\n");
        assert!(!outcome.drew);
        assert!(text.contains("its first store ran"), "{text}");
        assert!(text.contains("ESR 0x1"), "{text}");
    }
}
