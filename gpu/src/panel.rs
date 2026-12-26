//! What the display allows the computer to save while the screen is lit, as
//! the firmware left it, and what i915 would set instead. Only read and
//! worked out: nothing of the display's is written.
//!
//! The display reads its picture from memory into a buffer, and shows it out
//! of that. A plane's watermarks say how full the buffer must be for the
//! memory to go away for so long: level 0 for its ordinary answers, and one
//! for each deeper sleep of the memory and the processor's package, which
//! takes longer to come back from. A level that isn't on forbids that sleep
//! while the screen is lit. How long each takes, the processor's power
//! controller says, asked through its mailbox (the only registers written
//! here, and none of the display's). The rest is worked out as i915's
//! `display/skl_watermark.c` does.
//!
//! Beyond that there's the panel refreshing itself from its own memory (PSR)
//! while the picture doesn't change, and the display's own sleep then (DC5,
//! DC6), for which Intel's DMC firmware must run.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ids::Platform;
use crate::regs::*;
use crate::vbt::Vbt;
use crate::Hardware;

/// How long the power controller may take to answer, as i915 waits for it.
const MAILBOX_TIMEOUT_US: u64 = 20_000;
/// How long the display's pictures are timed.
const TIMED_US: u64 = 300_000;
/// How many levels there are, from display version 13 on.
const LEVELS: usize = 6;

/// Asks the processor's power controller for `what` (i915's
/// `__snb_pcode_rw`, reading).
fn ask(hw: &mut impl Hardware, what: u32, of: u32) -> Result<u32, String> {
    if hw.read(MAILBOX) & MAILBOX_BUSY != 0 {
        return Err(String::from("its mailbox is in use"));
    }
    hw.write(MAILBOX_DATA_0, of);
    hw.write(MAILBOX_DATA_1, 0);
    hw.write(MAILBOX, MAILBOX_BUSY | what);
    let (answer, done) = hw.wait(MAILBOX, MAILBOX_TIMEOUT_US, |mailbox| mailbox & MAILBOX_BUSY == 0);
    if !done {
        return Err(format!("it didn't answer within {} ms", MAILBOX_TIMEOUT_US / 1000));
    }
    match answer & MAILBOX_ERROR {
        0 => Ok(hw.read(MAILBOX_DATA_0)),
        error => Err(format!("it refused (error {error:#x})")),
    }
}

/// How long the memory takes to answer at each level, in microseconds (0:
/// there's no such level): i915's `skl_read_wm_latency`.
fn latencies(hw: &mut impl Hardware) -> Result<[u32; LEVELS], String> {
    let (first, second) = (ask(hw, MAILBOX_LATENCY, 0)?.to_le_bytes(), ask(hw, MAILBOX_LATENCY, 1)?.to_le_bytes());
    Ok(adjusted(core::array::from_fn(|level| if level < 4 { first[level] } else { second[level - 4] } as u32)))
}

/// i915's `adjust_wm_latency`.
fn adjusted(mut us: [u32; LEVELS]) -> [u32; LEVELS] {
    let there = (1..LEVELS).find(|&level| us[level] == 0).unwrap_or(LEVELS);
    us[there..].fill(0);
    for level in 1..there {
        us[level] = us[level].max(us[level - 1]);
    }
    if us[0] == 0 {
        // (Then they're without the time to read.)
        us[..there].iter_mut().for_each(|us| *us += 3);
    }
    us
}

/// How the display goes through a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Timing {
    /// Pixels a line and lines a picture, with what isn't seen.
    across: u32,
    down: u32,
    /// The lines that aren't seen.
    blank: u32,
    /// Thousands of pixels a second.
    khz: u32,
}

impl Timing {
    /// Reads it, and times a few pictures for how fast.
    fn read(hw: &mut impl Hardware) -> Option<Timing> {
        let (horizontal, vertical) = (hw.read(TRANSCODER_HORIZONTAL), hw.read(TRANSCODER_VERTICAL));
        let (across, down) = ((horizontal >> 16) + 1, (vertical >> 16) + 1);
        let blank = down.checked_sub((vertical & 0xFFFF) + 1)?;
        let mut next = || {
            let before = hw.read(PIPE_A_FRAMES);
            let (frames, came) = hw.wait(PIPE_A_FRAMES, 100_000, |frames| frames != before);
            let now = hw.micros();
            hw.rest(TIMED_US);
            came.then_some((frames, now))
        };
        let ((first, start), (last, end)) = (next()?, next()?);
        let frames = last.wrapping_sub(first) as u64;
        let khz = across as u64 * down as u64 * frames * 1000 / (end - start).max(1);
        (frames > 0).then_some(Timing { across, down, blank, khz: khz as u32 })
    }

    /// Pictures a second, in tenths.
    fn rate(&self) -> u64 {
        (self.khz as u64 * 10_000 + self.across as u64 * self.down as u64 / 2) / (self.across as u64 * self.down as u64)
    }

    /// How many lines `us` microseconds are, rounded up.
    fn lines(&self, us: u32) -> u32 {
        (us as u64 * self.khz as u64).div_ceil(self.across as u64 * 1000) as u32
    }
}

/// A watermark: so many blocks of the buffer (512 bytes each), and lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Mark {
    on: bool,
    blocks: u32,
    lines: u32,
}

impl Mark {
    fn decode(register: u32) -> Mark {
        Mark { on: register >> 31 != 0, blocks: register & 0x1FFF, lines: register >> 14 & 0x1FFF }
    }

    fn text(&self) -> String {
        if self.on { format!("{}/{}", self.blocks, self.lines) } else { String::from("off") }
    }
}

/// The watermark for memory that takes `latency` microseconds, and how many
/// blocks of the buffer the plane must have for it: i915's
/// `skl_compute_plane_wm`, for plain rows of 32-bit pixels, `width` a line.
/// `before` is the level below's.
fn mark(timing: &Timing, width: u32, latency: u32, before: Mark) -> Option<(Mark, u32)> {
    if latency == 0 {
        return None;
    }
    // (In 65536ths of a block, as there.)
    let (latency, khz) = (latency as u64, timing.khz as u64);
    let line = (width as u64 * 4).div_ceil(512) + 1;
    let by_time = ((latency * khz * 4) << 16).div_ceil(512_000) + (1 << 16);
    let by_lines = (timing.lines(latency as u32) as u64 * line) << 16;
    let line_us = (timing.across as u64 * 1000).div_ceil(khz.max(1));
    let selected = if latency >= line_us { by_lines } else { by_time };
    let blocks = (selected.div_ceil(1 << 16) + 1).max(line).max(before.blocks as u64) as u32;
    let lines = selected.div_ceil(line << 16).max(before.lines as u64) as u32;
    (lines <= 255).then(|| (Mark { on: true, blocks, lines }, blocks + blocks.div_ceil(10) + 1))
}

/// What i915 would set for each level, with `room` blocks of the buffer for
/// the plane.
fn marks(timing: &Timing, width: u32, latencies: &[u32; LEVELS], room: u32) -> [Mark; LEVELS] {
    let mut marks = [Mark::default(); LEVELS];
    let mut before = Mark::default();
    for (level, &latency) in latencies.iter().enumerate() {
        let (mark, needs) = mark(timing, width, latency, before).unwrap_or((Mark::default(), u32::MAX));
        before = mark;
        if needs <= room {
            marks[level] = mark;
        }
    }
    // What the memory takes must fit between two pictures (its level 0's
    // time is in its lines): `skl_wm_check_vblank`.
    let first = 1 + timing.lines(20) + marks[0].lines;
    for level in 1..LEVELS {
        marks[level].on &= first + timing.lines(latencies[level]) <= timing.blank;
    }
    marks
}

/// The same for the memory changing its speed (SAGV), away for `us` more than
/// at level 0, whose watermark is `first`: `skl_compute_sagv_wm`.
fn speed_change(timing: &Timing, width: u32, latency: u32, us: u32, first: Mark, room: u32) -> Mark {
    let fits = 1 + timing.lines(20) + first.lines + timing.lines(us) <= timing.blank;
    mark(timing, width, latency + us, first).filter(|&(_, needs)| us != 0 && fits && needs <= room).unwrap_or_default().0
}

/// The last level that's on without one before it that isn't.
fn deepest(marks: &[Mark; LEVELS]) -> Option<usize> {
    marks.iter().take_while(|mark| mark.on).count().checked_sub(1)
}

/// What `marks` let the memory do.
fn allows(marks: &[Mark; LEVELS], latencies: Option<&[u32; LEVELS]>) -> String {
    match (deepest(marks), latencies) {
        (None, _) => String::from("no level is on"),
        (Some(level), Some(us)) => format!("the memory may take up to {} us (level {level} of {})", us[level], LEVELS - 1),
        (Some(level), None) => format!("the memory may go down to level {level} of {}", LEVELS - 1),
    }
}

/// Watermarks: the firmware's, and i915's.
fn watermarks(hw: &mut impl Hardware, lines: &mut Vec<String>) {
    let firmware: [Mark; LEVELS] = core::array::from_fn(|level| Mark::decode(hw.read(plane_a_watermark(level as u32))));
    let [memory_speed, moving, buffer, arbiter] =
        [PLANE_A_WATERMARK_SAGV, PLANE_A_WATERMARK_TRANSITION, PLANE_A_BUFFER, DISPLAY_ARBITER].map(|register| hw.read(register));
    let end = buffer >> 16 & 0x1FFF;
    let room = if end == 0 { 0 } else { end + 1 - (buffer & 0x1FFF).min(end) };
    let list = |marks: &[Mark]| marks.iter().map(Mark::text).collect::<Vec<_>>().join(", ");
    let on = |yes: bool| if yes { "on" } else { "off" };
    lines.push(format!(
        "Watermarks (blocks/lines), as the firmware left them: {}; for the memory changing its speed (SAGV) {}, on the way there {}; IPC {}; the plane has {room} blocks of buffer",
        list(&firmware),
        Mark::decode(memory_speed).text(),
        on(moving >> 31 != 0),
        on(arbiter & ARBITER_IPC != 0)
    ));
    let width = (hw.read(PLANE_A_SIZE) & 0xFFFF) + 1;
    let timing = Timing::read(hw);
    if let Some(timing) = &timing {
        lines.push(format!(
            "The display goes through {} x {} pixels a picture, {}.{} pictures a second: {}.{:03} MHz, {} lines of them blank ({} us)",
            timing.across,
            timing.down,
            timing.rate() / 10,
            timing.rate() % 10,
            timing.khz / 1000,
            timing.khz % 1000,
            timing.blank,
            timing.blank as u64 * timing.across as u64 * 1000 / timing.khz.max(1) as u64
        ));
    }
    let latencies = match latencies(hw) {
        Ok(latencies) => latencies,
        Err(why) => {
            lines.push(format!("The processor's power controller was asked how long the memory takes to answer: {why}"));
            lines.push(format!("So the firmware allows this: {}", allows(&firmware, None)));
            return;
        }
    };
    let block_time = ask(hw, MAILBOX_SAGV_TIME, 0);
    let times: Vec<String> = latencies.iter().map(|us| format!("{us}")).collect();
    let sagv = match &block_time {
        Ok(us) => format!("{us} us more while it changes its speed"),
        Err(why) => format!("how long it takes to change its speed: {why}"),
    };
    lines.push(format!("The memory takes {} us to answer, by level; {sagv}", times.join(", ")));
    let Some(timing) = timing else {
        lines.push(format!("So the firmware allows this: {}. The display's pictures don't change over, so what i915 would set can't be worked out", allows(&firmware, Some(&latencies))));
        return;
    };
    let ours = marks(&timing, width, &latencies, room);
    let change = speed_change(&timing, width, latencies[0], block_time.unwrap_or(0), ours[0], room);
    lines.push(format!(
        "i915 would set, with that buffer: {}; for the memory changing its speed {}, on the way there {} blocks; IPC on",
        list(&ours),
        change.text(),
        // (`skl_compute_transition_wm`)
        ours[0].blocks + 14
    ));
    lines.push(format!("So the firmware allows this: {}; i915 would: {}", allows(&firmware, Some(&latencies)), allows(&ours, Some(&latencies))));
}

/// EDP_PSR_CTL as i915 would set it (`hsw_activate_psr1`), for a panel that
/// isn't slower than most (it says so itself, and which second training
/// pattern it knows: bit 11).
fn refresh_control(how: &crate::vbt::SelfRefresh) -> u32 {
    let most_sleep = 0x1F << 20;
    let check = 1 << 10;
    // (The fourth pattern isn't used: 3 is none.)
    let patterns = 3 << 6 | (how.first as u32 & 3) << 4 | (how.second as u32 & 3) << 8;
    1 << 31 | (how.link_stays as u32) << 27 | most_sleep | check | patterns | how.idle_frames.max(6) as u32
}

/// The panel refreshing itself, and the display's own sleep.
fn self_refresh(hw: &mut impl Hardware, vbt: &Result<Vbt, String>, lines: &mut Vec<String>) {
    let [first, first_state, second, second_state] =
        [PANEL_REFRESH_CONTROL, PANEL_REFRESH_STATUS, PANEL_REFRESH_2_CONTROL, PANEL_REFRESH_2_STATUS].map(|register| hw.read(register));
    let now = match (first >> 31 != 0, second >> 31 != 0) {
        (false, false) => "off",
        (true, false) => "on (PSR)",
        (_, true) => "on (PSR2)",
    };
    let says = match vbt {
        Err(why) => format!("whether the panel can isn't known: {why}"),
        Ok(vbt) => {
            let version = vbt.version;
            match (vbt.refreshes_itself, vbt.panel) {
                (Some(true), _) => format!("the firmware's table (version {version}) says the panel can"),
                (Some(false), _) => format!("the firmware's table (version {version}) says not to use it with this panel"),
                (None, _) => format!("the firmware's table (version {version}) says some panels can, and this one must be asked which it is"),
            }
        }
    };
    let mut line = format!("The panel refreshing itself (PSR): {now} (EDP_PSR_CTL {first:#010x}, status {first_state:#010x}; EDP_PSR2_CTL {second:#010x}, status {second_state:#010x}); {says}");
    if let Ok(Vbt { refreshes_itself: Some(true), how: Some(how), .. }) = vbt {
        line += &format!(". i915 would first ask the panel itself, over the link, then set EDP_PSR_CTL to about {:#010x}", refresh_control(how));
    }
    lines.push(line);

    let [state, program, stack, dc5, dc6] = [DISPLAY_SLEEP, DMC_PROGRAM, DMC_STACK, DC5_COUNT, DC6_COUNT].map(|register| hw.read(register));
    let allowed = ["not allowed", "DC5 allowed", "DC5 and DC6 allowed", "DC3CO allowed"][(state & 3) as usize];
    let loaded = if program == 0 || program == u32::MAX { "isn't there" } else { "is there" };
    lines.push(format!(
        "The display's own sleep: {allowed} (DC_STATE_EN {state:#x}), entered {dc5} and {dc6} times (DC5, DC6); the DMC firmware it needs {loaded} ({program:#x}, {stack:#x})"
    ));
}

/// What the display allows, and what i915 would set, line by line. The
/// screen must be lit, on pipe A.
pub fn report(hw: &mut impl Hardware, platform: &Platform, vbt: &Result<Vbt, String>) -> Vec<String> {
    let mut lines = Vec::new();
    if hw.read(PLANE_A_CONTROL) & PLANE_ENABLE == 0 {
        return lines;
    }
    if platform.display < 13 {
        lines.push(format!("Watermarks: only read on display version 13 so far, not {}", platform.display));
    } else {
        watermarks(hw, &mut lines);
    }
    self_refresh(hw, vbt, &mut lines);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{CachedRam, Sim};
    use crate::vbt::SelfRefresh;
    use crate::{ids, vbt};

    /// 1920 x 1080 at 60 Hz, as most screens do it, and a laptop's at 144.
    const COMMON: Timing = Timing { across: 2200, down: 1125, blank: 45, khz: 148_500 };
    const FAST: Timing = Timing { across: 2080, down: 1157, blank: 77, khz: 346_500 };

    fn text(marks: &[Mark]) -> String {
        marks.iter().map(Mark::text).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn works_out_what_i915_does() {
        // By hand, from its formulas: a line is 16 blocks, and takes 14.8
        // us (so level 0 goes by time, and the rest by lines).
        let latencies = [4, 54, 54, 54, 73, 103];
        assert_eq!(text(&marks(&COMMON, 1920, &latencies, 1024)), "16/1 65/4 65/4 65/4 81/5 113/7");
        // A line takes 6 us: 54 us are 9 lines, 73 are 13, and 103 are 18.
        assert_eq!(text(&marks(&FAST, 1920, &latencies, 1024)), "16/1 145/9 145/9 145/9 209/13 289/18");
        // What doesn't fit in the buffer is off: 113 blocks need 126.
        assert_eq!(text(&marks(&COMMON, 1920, &latencies, 126)), "16/1 65/4 65/4 65/4 81/5 113/7");
        assert_eq!(text(&marks(&COMMON, 1920, &latencies, 125)), "16/1 65/4 65/4 65/4 81/5 off");
        // Nor in the time between two pictures: 1 line, 2 for the first
        // reads, 1 for level 0, and 4 to 7.
        assert_eq!(text(&marks(&Timing { blank: 11, ..COMMON }, 1920, &latencies, 1024)), "16/1 65/4 65/4 65/4 81/5 113/7");
        assert_eq!(text(&marks(&Timing { blank: 9, ..COMMON }, 1920, &latencies, 1024)), "16/1 65/4 65/4 65/4 81/5 off");
        assert_eq!(text(&marks(&Timing { blank: 3, ..COMMON }, 1920, &latencies, 1024)), "16/1 off off off off off");
        // Levels there aren't.
        let marks = marks(&COMMON, 1920, &[4, 54, 0, 0, 0, 0], 1024);
        assert_eq!(text(&marks), "16/1 65/4 off off off off");
        assert_eq!(deepest(&marks), Some(1));
        assert_eq!(allows(&marks, None), "the memory may go down to level 1 of 5");
        // The firmware's, with one left out: it can't be got past.
        let on = Mark { on: true, ..Mark::default() };
        assert_eq!(deepest(&[on, on, Mark::default(), on, on, on]), Some(1));
        assert_eq!(deepest(&[Mark::default(); LEVELS]), None);
        // More lines than there's room to say.
        assert!(mark(&COMMON, 1920, 3700, Mark::default()).is_some() && mark(&COMMON, 1920, 3800, Mark::default()).is_none());
        // A line takes 10 us: 9 go by time and need more than 10, by lines,
        // so the level above gets as much as the one below.
        let even = Timing { khz: 220_000, ..COMMON };
        let below = mark(&even, 1920, 9, Mark::default()).unwrap().0;
        assert_eq!((below.text().as_str(), mark(&even, 1920, 10, Mark::default()).unwrap().0.text().as_str()), ("18/2", "17/1"));
        assert_eq!(mark(&even, 1920, 10, below).unwrap().0.text(), "18/2");
    }

    #[test]
    fn while_the_memory_changes_its_speed() {
        let first = mark(&COMMON, 1920, 4, Mark::default()).unwrap().0;
        let change = |timing: &Timing, us: u32, room: u32| speed_change(timing, 1920, 4, us, first, room).text();
        assert_eq!(change(&COMMON, 20, 1024), "33/2");
        // 33 blocks need 38; and 1 line, 2, 1 and 2 must fit.
        assert_eq!((change(&COMMON, 20, 38).as_str(), change(&COMMON, 20, 37).as_str()), ("33/2", "off"));
        assert_eq!((change(&Timing { blank: 6, ..COMMON }, 20, 1024).as_str(), change(&Timing { blank: 5, ..COMMON }, 20, 1024).as_str()), ("33/2", "off"));
        // Not said how long it takes: not allowed.
        assert_eq!(change(&COMMON, 0, 1024), "off");
    }

    #[test]
    fn makes_sense_of_the_latencies() {
        assert_eq!(adjusted([4, 54, 54, 54, 73, 103]), [4, 54, 54, 54, 73, 103]);
        assert_eq!(adjusted([0, 51, 40, 51, 0, 103]), [3, 54, 54, 54, 0, 0]);
        assert_eq!(adjusted([0, 0, 40, 51, 0, 103]), [3, 0, 0, 0, 0, 0]);
    }

    fn reported(sim: &mut Sim<CachedRam>, vbt: &Result<Vbt, String>) -> String {
        let lines = report(sim, &ids::lookup(0x46A3).unwrap(), vbt);
        assert!(sim.errors.is_empty(), "{:#?}", sim.errors);
        // Nothing of the display's is written, whatever it finds.
        assert!(sim.wrote.iter().all(|register| [0x13_8124, 0x13_8128, 0x13_812C].contains(register)), "{:x?}", sim.wrote);
        lines.join("\n")
    }

    #[test]
    fn says_what_the_firmware_left() {
        let mut sim = Sim::new();
        let vbt = Ok(vbt::parse(&vbt::tests::table(250, 2, 4)).unwrap());
        let text = reported(&mut sim, &vbt);
        eprintln!("{text}");
        for part in [
            "as the firmware left them: 160/1, off, off, off, off, off; for the memory changing its speed (SAGV) off",
            "IPC off; the plane has 1024 blocks",
            "2200 x 1125 pixels a picture, 60.0 pictures a second: 148.",
            "The memory takes 4, 54, 54, 54, 73, 103 us to answer, by level; 20 us more",
            "i915 would set, with that buffer: 16/1, 65/4, 65/4, 65/4, 81/5, 113/7; for the memory changing its speed 33/2, on the way there 30 blocks",
            "the memory may take up to 4 us (level 0 of 5); i915 would: the memory may take up to 103 us (level 5 of 5)",
            "(PSR): off",
            "(version 250) says the panel can. i915 would first ask the panel itself",
            "EDP_PSR_CTL to about 0x81f004d7",
            "not allowed (DC_STATE_EN 0x0)",
            "it needs isn't there",
        ] {
            assert!(text.contains(part), "no {part:?} in\n{text}");
        }
        // On already, and no table.
        sim.change(PANEL_REFRESH_CONTROL, 1 << 31);
        let text = reported(&mut sim, &Err(String::from("there's no table")));
        assert!(text.contains("(PSR): on (PSR)") && text.contains("whether the panel can isn't known: there's no table"), "{text}");
    }

    #[test]
    fn takes_no_for_an_answer() {
        let nothing = Err(String::new());
        let mut sim = Sim::new();
        sim.mailbox_refuses = true;
        assert!(reported(&mut sim, &nothing).contains("it refused (error 0x1)"));
        let mut sim = Sim::new();
        sim.mailbox_dead = true;
        let start = sim.micros();
        assert!(reported(&mut sim, &nothing).contains("it didn't answer within 20 ms"));
        assert!(sim.micros() - start < 1_000_000);
        // Someone else's question, still there: it's left alone.
        sim.wrote.clear();
        assert!(reported(&mut sim, &nothing).contains("its mailbox is in use"));
        assert!(sim.wrote.is_empty());
        // The display stands still.
        let mut sim = Sim::new();
        sim.no_blanks = true;
        assert!(reported(&mut sim, &nothing).contains("The display's pictures don't change over"));
        // The panel is on another pipe, or it's an older display.
        let mut sim = Sim::new();
        sim.change(PLANE_A_CONTROL, PLANE_ENABLE);
        assert_eq!(reported(&mut sim, &nothing), "");
        let lines = report(&mut Sim::new(), &ids::lookup(0x9A49).unwrap(), &nothing);
        assert!(lines[0].contains("only read on display version 13") && lines.len() == 3, "{lines:?}");
    }

    #[test]
    fn the_panels_control() {
        // (Bits as i915's EDP_PSR_* say: on, link, most sleep, idle frames.)
        let how = SelfRefresh { link_stays: false, idle_frames: 0, first: 0, second: 0 };
        assert_eq!(refresh_control(&how), 0x81F0_04C6);
        assert_eq!(refresh_control(&SelfRefresh { link_stays: true, idle_frames: 9, first: 3, second: 2 }), 0x89F0_06F9);
    }
}
