//! The chip's interrupts: an engine having come to an MI_USER_INTERRUPT,
//! and the display having gone over to another picture. They only end a
//! wait early: whoever waits looks at memory or a register to see whether
//! it's over, and has a time-out. If interrupts don't come, or come for
//! nothing, waits go on without them.
//!
//! i915's `i915_irq.c` (`gen11_irq_handler`), `gt/intel_gt_irq.c` and
//! `display/intel_display_irq.c`: the kernel's handler turns all of them
//! off with one write (as `gen11_master_intr_disable` does) and wakes who
//! waits; [`Interrupts::take`] finds out what they were for, and turns them
//! on again.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Hardware;
use crate::regs::*;

pub struct Interrupts {
    /// What registers said before, in the order they were changed.
    before: Vec<(u32, u32)>,
    /// They aren't of use: waiting without them.
    pub given_up: Option<&'static str>,
    /// How often a wait ended without one, though what it was for had
    /// happened.
    missed: u32,
    /// How many came for each.
    pub engines: u32,
    pub flips: u32,
    pub nothing: u32,
    /// How often the display ran out of pixels to show.
    pub underruns: u32,
}

/// The longest wait for one (they may not come at all).
const LONGEST_WAIT_US: u64 = 25_000;
/// How often to look without them.
const POLL_US: u64 = 1000;
/// How many may be missed, or come for nothing, till they're given up.
const MOST_MISSED: u32 = 3;
const MOST_FOR_NOTHING: u32 = 100;
/// How long an engine's interrupt may take to say what it is (i915 thinks
/// 100 us enough).
const IDENTITY_TIMEOUT_US: u64 = 100;

/// Asks each engine that interrupted what for, and tells `told` its bit and
/// the answer. The chip forgets that they did only once they've been asked
/// (`gen11_gt_reset_one_iir`).
fn ask_engines(hw: &mut impl Hardware, mut told: impl FnMut(u32, u32)) {
    let engines = hw.read(ENGINES_INTERRUPTING);
    for bit in (0..32).filter(|bit| engines & 1 << bit != 0) {
        hw.write(INTERRUPT_SELECTOR, 1 << bit);
        let (identity, there) = hw.wait(INTERRUPT_IDENTITY, IDENTITY_TIMEOUT_US, |value| value & IDENTITY_VALID != 0);
        if there {
            hw.write(INTERRUPT_IDENTITY, IDENTITY_VALID);
            told(bit, identity);
        }
    }
    hw.write(ENGINES_INTERRUPTING, engines);
}

/// Turns them all off, as the handler does.
pub fn off(hw: &mut impl Hardware) {
    hw.write(INTERRUPTS, 0);
    hw.read(INTERRUPTS);
}

/// Sets a register, noting what it said if that was something else.
fn set(hw: &mut impl Hardware, before: &mut Vec<(u32, u32)>, register: u32, value: u32) {
    let was = hw.read(register);
    if was != value {
        before.push((register, was));
        hw.write(register, value);
    }
}

impl Interrupts {
    /// Has the chip interrupt for the blitter's and the render engine's
    /// MI_USER_INTERRUPTs and for page flips, and for nothing else.
    pub fn start(hw: &mut impl Hardware) -> Interrupts {
        let mut before = Vec::from([(INTERRUPTS, hw.read(INTERRUPTS) & INTERRUPTS_ON)]);
        off(hw);
        for register in OTHER_INTERRUPTS {
            set(hw, &mut before, register, 0);
        }
        // The display's: none, what there was forgotten (twice: it can
        // hold two), then page flips. Underruns are noted only.
        set(hw, &mut before, PIPE_A_MASK, u32::MAX);
        set(hw, &mut before, PIPE_A_INTERRUPTS, 0);
        for _ in 0..2 {
            hw.write(PIPE_A_HAPPENED, u32::MAX);
            hw.read(PIPE_A_HAPPENED);
        }
        set(hw, &mut before, PIPE_A_INTERRUPTS, PIPE_FLIP_DONE);
        set(hw, &mut before, PIPE_A_MASK, !(PIPE_FLIP_DONE | PIPE_UNDERRUN));
        set(hw, &mut before, DISPLAY_INTERRUPTS, DISPLAY_INTERRUPTS_ON);
        // The engines', the same way.
        set(hw, &mut before, ENGINE_INTERRUPTS, 0);
        ask_engines(hw, |_, _| {});
        set(hw, &mut before, ENGINE_INTERRUPTS, USER_INTERRUPT << 16 | USER_INTERRUPT);
        set(hw, &mut before, RENDER_INTERRUPT_MASK, !(USER_INTERRUPT << 16));
        set(hw, &mut before, BLITTER_INTERRUPT_MASK, !(USER_INTERRUPT << 16));
        hw.write(INTERRUPTS, INTERRUPTS_ON);
        hw.read(INTERRUPTS);
        Interrupts { before, given_up: None, missed: 0, engines: 0, flips: 0, nothing: 0, underruns: 0 }
    }

    /// All as it was, and what came late forgotten.
    pub fn stop(self, hw: &mut impl Hardware) {
        off(hw);
        hw.write(PIPE_A_INTERRUPTS, 0);
        hw.write(ENGINE_INTERRUPTS, 0);
        let late = hw.read(PIPE_A_HAPPENED);
        hw.write(PIPE_A_HAPPENED, late);
        ask_engines(hw, |_, _| {});
        for (register, was) in self.before.into_iter().rev() {
            hw.write(register, was);
            hw.read(register);
        }
    }

    /// Waits for one, for up to `micros` microseconds, or for as long as
    /// it's worth waiting for one that may have got lost. Whether one came.
    pub fn wait(&mut self, hw: &mut impl Hardware, micros: u64) -> bool {
        if self.given_up.is_some() {
            hw.rest(micros.min(POLL_US));
            return false;
        }
        let came = hw.wait_interrupt(micros.min(LONGEST_WAIT_US));
        if came {
            self.take(hw);
        }
        came
    }

    /// To be told once what a wait was for has happened: whether an
    /// interrupt had ended it.
    pub fn over(&mut self, by_interrupt: bool) {
        if by_interrupt {
            self.missed = 0;
        } else {
            self.missed += 1;
            if self.missed >= MOST_MISSED {
                self.given_up.get_or_insert("they didn't come");
            }
        }
    }

    /// How many came.
    pub fn count(&self) -> u32 {
        self.engines + self.flips + self.nothing
    }

    /// Finds out what the chip interrupted for, and turns interrupts on
    /// again.
    fn take(&mut self, hw: &mut impl Hardware) {
        off(hw);
        let which = hw.read(INTERRUPTS);
        let mut for_nothing = true;
        if which & 1 != 0 {
            ask_engines(hw, |bit, identity| {
                if identity & USER_INTERRUPT != 0 && matches!(bit, RENDER_INTERRUPT_BIT | BLITTER_INTERRUPT_BIT) {
                    self.engines += 1;
                    for_nothing = false;
                }
            });
        }
        if which & INTERRUPTS_OF_DISPLAY != 0 {
            let display = hw.read(DISPLAY_INTERRUPTS);
            hw.write(DISPLAY_INTERRUPTS, 0);
            if display & INTERRUPTS_OF_PIPE_A != 0 {
                let happened = hw.read(PIPE_A_HAPPENED);
                hw.write(PIPE_A_HAPPENED, happened);
                self.underruns += (happened & PIPE_UNDERRUN != 0) as u32;
                if happened & PIPE_FLIP_DONE != 0 {
                    self.flips += 1;
                    for_nothing = false;
                }
            }
            hw.write(DISPLAY_INTERRUPTS, DISPLAY_INTERRUPTS_ON);
        }
        if for_nothing {
            self.nothing += 1;
            if self.nothing >= MOST_FOR_NOTHING {
                // Something keeps on that can't be found: they stay off.
                self.given_up.get_or_insert("they came for nothing");
                return;
            }
        }
        hw.write(INTERRUPTS, INTERRUPTS_ON);
        hw.read(INTERRUPTS);
    }

    pub fn text(&self) -> String {
        let mut text = format!("{} for engines, {} for page flips, {} for nothing", self.engines, self.flips, self.nothing);
        if let Some(why) = self.given_up {
            text += &format!("; given up ({why}): waiting without them");
        }
        if self.underruns != 0 {
            text += &format!("; the display ran out of pixels {} times", self.underruns);
        }
        text
    }
}
