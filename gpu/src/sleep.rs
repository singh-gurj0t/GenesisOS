//! The GT's sleep between jobs, RC6: the engines, their caches and most of
//! their registers without power, all of it kept in memory the firmware set
//! aside. The processor's package can't go to its own deep sleep (PC8, PC10)
//! while the GT is awake.
//!
//! This is what i915's `gt/intel_rc6.c` does on these chips. Turning it on
//! ([`turn_on`]) is `gen11_rc6_enable`: with every part of the chip woken,
//! first what the firmware left is turned off, then how long the parts must
//! be idle is set, and which of them may lose their power alone. After that
//! there are two states:
//!
//! - [`unpark`]: an engine has, or gets, work. The chip's timers send the GT
//!   to sleep if it's idle for long.
//! - [`park`]: no engine has any. The timers are off, and the GT is told to
//!   sleep at once.
//!
//! Forcewake wakes it in both, and it sleeps again once that's let go.
//!
//! i915 checks on some chips that the firmware set aside memory for the
//! GT's registers; on these it doesn't, so [`turn_on`] only says where that
//! is. But it looks for itself whether the GT slept, wakes when asked, and
//! still knows what it was set to, and turns it all off again if not.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::forcewake::{self, Domain};
use crate::ids::Platform;
use crate::info::{self, Fuses};
use crate::regs::*;
use crate::Hardware;

/// i915's `ctl_enable`: RC6, by the timers, which look at each interval
/// alone.
const BY_TIMERS: u32 = RC_CONTROL_TIMERS | RC_CONTROL_RC6 | RC_CONTROL_BY_INTERVAL;

/// How long [`turn_on`] watches whether the GT sleeps when told to, in
/// microseconds, whether it does again after it was woken, and whether it
/// does by its timers (they look every 160 ms).
const WATCH_US: u64 = 200_000;
const WATCH_AGAIN_US: u64 = 100_000;
const WATCH_TIMERS_US: u64 = 500_000;

/// RC6 as it was turned on: what the firmware had in the registers, to put
/// back.
#[derive(Debug)]
pub struct Sleep {
    firmware: Vec<(u32, u32)>,
    domains: Vec<Domain>,
}

/// What i915 sets, in its order: the timers' thresholds, then the idle
/// times of the parts that lose their power alone.
fn settings(fuses: &Fuses) -> Vec<(u32, u32)> {
    let present = |mask: u8| (0..8u8).filter(move |n| mask & 1 << n != 0);
    let engines = [RENDER_BASE, BLITTER_BASE].into_iter().chain(present(fuses.video).map(video_base)).chain(present(fuses.video_enhance).map(video_enhance_base));
    let mut settings = Vec::from([
        (RC6_WAKE_RATE_LIMIT, 54 << 16 | 85),
        (MEDIA_WAKE_RATE_LIMIT, 150),
        // 160 ms.
        (RC_EVALUATION_INTERVAL, 125_000),
        (RC_IDLE_HYSTERESIS, 25),
    ]);
    settings.extend(engines.map(|base| (base + RING_MAX_IDLE, 10)));
    settings.extend([
        (GUC_MAX_IDLE_COUNT, 10),
        (RC_SLEEP, 0),
        // Idle for 64 ms of those 160.
        (RC6_THRESHOLD, 50_000),
        (MEDIA_IDLE_HYSTERESIS, 60),
        (RENDER_IDLE_HYSTERESIS, 60),
    ]);
    settings
}

/// GEN9_PG_ENABLE: all that's there may lose its power alone.
fn power_gating(fuses: &Fuses) -> u32 {
    let video = (0..8).filter(|n| fuses.video & 1 << n != 0).map(power_gating_video).fold(0, |all, bits| all | bits);
    POWER_GATING_RENDER | POWER_GATING_MEDIA | POWER_GATING_MEDIA_SAMPLER | video
}

/// i915's `__intel_rc6_disable`. All must be awake.
fn disable(hw: &mut impl Hardware) {
    hw.write(POWER_GATING, 0);
    hw.write(RC_CONTROL, 0);
    hw.write(RC_STATE, 0);
}

/// Before an engine gets work (`intel_rc6_unpark`): the GT sleeps by its
/// timers only. It must be awake.
pub fn unpark(hw: &mut impl Hardware) {
    hw.write(RC_CONTROL, BY_TIMERS);
}

/// Once no engine has any (`intel_rc6_park`): it sleeps as soon as it's let
/// go. It must be awake.
pub fn park(hw: &mut impl Hardware) {
    hw.write(RC_CONTROL, RC_CONTROL_RC6);
    hw.write(RC_STATE, RC_STATE_RC6);
}

/// How long the GT has slept, in units of 1.28 us (it wraps every hour and
/// a half). Always answers, and wakes nothing.
pub fn count(hw: &mut impl Hardware) -> u32 {
    hw.read(RC6_RESIDENCY)
}

/// Microseconds slept between two [`count`]s.
pub fn slept(before: u32, after: u32) -> u64 {
    after.wrapping_sub(before) as u64 * 1280 / 1000
}

/// How much of `micros` the GT slept, for `gpu` and `power`: `slept`
/// microseconds, with RC6 as Genesis turned it on (`ours`) or as the
/// firmware left it.
pub fn line(ours: bool, slept: u64, micros: u64) -> String {
    let tenths = (slept * 1000 / micros.max(1)).min(1000);
    format!(
        "The GT slept (RC6) {}.{}% of {}.{} s ({})",
        tenths / 10,
        tenths % 10,
        micros / 1_000_000,
        micros % 1_000_000 / 100_000,
        if ours { "turned on by 'gpu sleep on'" } else { "as the firmware left it; 'gpu sleep on' turns it on" }
    )
}

/// What RC_CONTROL and RC_STATE say, in words.
pub fn mode(control: u32, state: u32) -> &'static str {
    match (control & RC_CONTROL_RC6 != 0, control & RC_CONTROL_TIMERS != 0, state & 7 << 16 == RC_STATE_RC6) {
        (false, _, _) => "off",
        (true, true, _) => "on, by the chip's timers",
        (true, false, true) => "on, at once when idle",
        (true, false, false) => "allowed, but nothing sends it there",
    }
}

/// How deep the GT sleeps now, from GEN6_GT_CORE_STATUS.
pub fn depth(core_status: u32) -> &'static str {
    match core_status & 7 {
        0 => "awake (RC0)",
        2 => "in RC3",
        3 => "in RC6",
        4 => "in RC7",
        _ => "in a state i915 doesn't name",
    }
}

/// Watches the GT for `micros` microseconds: how many it slept, and how many
/// went by.
pub fn watch(hw: &mut impl Hardware, micros: u64) -> (u64, u64) {
    let (before, start) = (count(hw), hw.micros());
    hw.rest(micros);
    let after = count(hw);
    (slept(before, after), hw.micros() - start)
}

/// The registers that say how it is, for a person to read.
fn state(hw: &mut impl Hardware) -> String {
    let [control, state, gating, status, location, base] = [RC_CONTROL, RC_STATE, POWER_GATING, GT_CORE_STATUS, RC6_LOCATION, RC6_CONTEXT_BASE].map(|register| hw.read(register));
    format!("RC_CONTROL {control:#010x}, RC_STATE {state:#010x}, PG_ENABLE {gating:#x}, GT_CORE_STATUS {status:#x}, RC6_LOCATION {location:#x}, RC6_CTX_BASE {base:#010x}")
}

/// Turns RC6 on, looks whether it works, and says how that went in `lines`.
/// `None`: it isn't on, and the chip is as before. Otherwise the GT sleeps
/// whenever it's let go, or (then `lines` says so) didn't wake to be put
/// back as it was.
pub fn turn_on(hw: &mut impl Hardware, platform: &Platform, lines: &mut Vec<String>) -> Option<Sleep> {
    // The fuses say which other parts there are to wake.
    let unchanged = |(domain, problem): (Domain, forcewake::Problem)| format!("Forcewake: the {} domain didn't wake: {}. Nothing was changed", domain.name(), problem.text());
    if let Err(why) = forcewake::get_render_and_gt(hw) {
        lines.push(unchanged(why));
        return None;
    }
    let fuses = info::read_fuses(hw, platform);
    forcewake::put_render_and_gt(hw);
    let domains = forcewake::all(fuses.video, fuses.video_enhance);
    if let Err(why) = forcewake::get_each(hw, &domains) {
        lines.push(unchanged(why));
        return None;
    }

    let (settings, gating) = (settings(&fuses), power_gating(&fuses));
    let mut firmware: Vec<(u32, u32)> = settings.iter().map(|&(register, _)| (register, hw.read(register))).collect();
    // (To go back in this order, what turns it on last.)
    firmware.extend([POWER_GATING, RC_STATE, RC_CONTROL].map(|register| (register, hw.read(register))));
    lines.push(format!("The firmware left RC6 {}: {}", mode(firmware[firmware.len() - 1].1, firmware[firmware.len() - 2].1), state(hw)));
    let values: Vec<String> = firmware.iter().map(|(register, value)| format!("{register:#x} {value:#x}")).collect();
    lines.push(format!("What it had, for 'gpu sleep off' to put back: {}", values.join(", ")));

    disable(hw);
    settings.iter().for_each(|&(register, value)| hw.write(register, value));
    hw.write(POWER_GATING, gating);
    let wrong = differing(hw, &settings, gating);
    if !wrong.is_empty() {
        lines.push(format!("Didn't take: {}", wrong.join(", ")));
    }
    park(hw);
    forcewake::put_each(hw, &domains);
    let sleep = Sleep { firmware, domains };

    let (slept, micros) = watch(hw, WATCH_US);
    lines.push(format!("Told to sleep, the GT slept {} of {} ms, and is {}", slept / 1000, micros / 1000, depth(hw.read(GT_CORE_STATUS))));
    if slept == 0 {
        return sleep.give_up(hw, true, lines);
    }

    // Awake again, it must be as it was set.
    let woken = match forcewake::get_each(hw, &sleep.domains) {
        Ok(woken) => woken,
        Err((domain, problem)) => {
            lines.push(format!("The {} domain didn't wake again: {}. Restart the computer", domain.name(), problem.text()));
            return Some(sleep);
        }
    };
    let longest = woken.iter().map(|woken| woken.micros).max().unwrap_or(0);
    let forgotten = differing(hw, &settings, gating);
    forcewake::put_each(hw, &sleep.domains);
    // (What never took isn't forgotten.)
    let forgotten: Vec<String> = forgotten.into_iter().filter(|line| !wrong.contains(line)).collect();
    if !forgotten.is_empty() {
        lines.push(format!("It woke in {longest} us, but had forgotten what it was set to: {}. The firmware can't have given it memory to keep that in", forgotten.join(", ")));
        return sleep.give_up(hw, false, lines);
    }
    lines.push(format!("It woke in {longest} us when asked, and still knew what it was set to"));

    let (again, micros) = watch(hw, WATCH_AGAIN_US);
    lines.push(format!("Let go, it slept {} of {} ms by itself", again / 1000, micros / 1000));
    Some(sleep)
}

/// Which registers don't say what they were set to.
fn differing(hw: &mut impl Hardware, settings: &[(u32, u32)], gating: u32) -> Vec<String> {
    settings
        .iter()
        .chain(&[(POWER_GATING, gating)])
        .filter_map(|&(register, value)| {
            let now = hw.read(register);
            (now != value).then(|| format!("{register:#x} is {now:#x}, not {value:#x}"))
        })
        .collect()
}

impl Sleep {
    /// Turns RC6 off again, after it didn't work. With `timers`, first looks
    /// whether the GT sleeps by its timers, for whoever looks into why.
    fn give_up(self, hw: &mut impl Hardware, timers: bool, lines: &mut Vec<String>) -> Option<Sleep> {
        if timers && forcewake::get_each(hw, &self.domains).is_ok() {
            lines.push(format!("It says: {}", state(hw)));
            unpark(hw);
            forcewake::put_each(hw, &self.domains);
            let (slept, micros) = watch(hw, WATCH_TIMERS_US);
            lines.push(format!("By its timers it slept {} of {} ms", slept / 1000, micros / 1000));
        }
        self.turn_off(hw, lines)
    }

    /// Turns RC6 off, and gives the registers the firmware's values back.
    /// `None` when that's done; the same again if the chip didn't wake for
    /// it.
    pub fn turn_off(self, hw: &mut impl Hardware, lines: &mut Vec<String>) -> Option<Sleep> {
        if let Err((domain, problem)) = forcewake::get_each(hw, &self.domains) {
            lines.push(format!("Forcewake: the {} domain didn't wake: {}. RC6 stays as it is: restart the computer", domain.name(), problem.text()));
            return Some(self);
        }
        disable(hw);
        self.firmware.iter().for_each(|&(register, value)| hw.write(register, value));
        lines.push(format!("RC6 is as the firmware left it again: {}", state(hw)));
        forcewake::put_each(hw, &self.domains);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{MI_BATCH_BUFFER_END, MI_NOOP};
    use crate::engine::{Gt, Kind, Work};
    use crate::ggtt::Room;
    use crate::screen::{Area, Desk};
    use crate::sim::{CachedRam, Sim};
    use crate::{blit, engine, ids, screen};
    use alloc::vec;

    const ROOM: Room = Room { from: 512 << 20, size: 4 << 30 };

    /// Every register that has to do with the GT's sleep.
    const REGISTERS: &[u32] = &[
        0xA090, 0xA094, 0xA09C, 0xA0A0, 0xA0A8, 0xA0AC, 0xA0B0, 0xA0B8, 0xA0C4, 0xA0C8, 0xA210, 0xC3E4, 0x2054, 0x2_2054, 0x1C_0054, 0x1D_0054, 0x1C_8054,
    ];
    /// Where its domains are asked to be awake.
    const REQUESTS: &[u32] = &[0xA188, 0xA278, 0xA540, 0xA548, 0xA560];

    fn platform() -> Platform {
        ids::lookup(0x46A3).unwrap()
    }

    /// What they say, the chip woken for it.
    fn values(sim: &mut Sim<CachedRam>) -> Vec<u32> {
        let domains = forcewake::all(0b101, 1);
        forcewake::get_each(sim, &domains).unwrap();
        let values = REGISTERS.iter().map(|&register| sim.read(register)).collect();
        forcewake::put_each(sim, &domains);
        values
    }

    fn nothing_wrong(sim: &Sim<CachedRam>) {
        assert!(sim.errors.is_empty(), "{:#?}", sim.errors);
        assert!(sim.ram.errors.is_empty(), "{:#?}", sim.ram.errors);
    }

    /// A chip with its sleep turned on.
    fn sleeping() -> (Sim<CachedRam>, Sleep) {
        let mut sim = Sim::new();
        let mut lines = Vec::new();
        let sleep = turn_on(&mut sim, &platform(), &mut lines).unwrap_or_else(|| panic!("{lines:#?}"));
        sim.sleeps = true;
        nothing_wrong(&sim);
        (sim, sleep)
    }

    /// How much of what `what` takes the GT sleeps, in hundredths.
    fn share(sim: &mut Sim<CachedRam>, what: impl FnOnce(&mut Sim<CachedRam>)) -> u64 {
        let (before, start) = (count(sim), sim.micros());
        what(sim);
        let after = count(sim);
        slept(before, after) * 100 / (sim.micros() - start)
    }

    #[test]
    fn turns_on_and_off() {
        for left_on in [false, true] {
            let mut sim = Sim::new();
            if left_on {
                sim.leave_sleeping();
            }
            let before = values(&mut sim);
            let mut lines = Vec::new();
            let sleep = turn_on(&mut sim, &platform(), &mut lines).unwrap();
            let text = lines.join("\n");
            eprintln!("{text}");
            assert!(text.contains(if left_on { "left RC6 on, by the chip's timers" } else { "left RC6 off" }), "{text}");
            assert!(text.contains("Told to sleep, the GT slept 199 of 200 ms, and is in RC6"), "{text}");
            assert!(text.contains("still knew what it was set to") && !text.contains("Didn't take"), "{text}");
            assert!(text.contains("Let go, it slept 99 of 100 ms by itself"), "{text}");
            assert_eq!(mode(values(&mut sim)[0], values(&mut sim)[1]), "on, at once when idle");
            assert!(share(&mut sim, |sim| sim.rest(1_000_000)) >= 99);
            // Nothing holds it awake.
            assert!(REQUESTS.iter().all(|&request| sim.read(request) == 0));
            nothing_wrong(&sim);

            let mut lines = Vec::new();
            assert!(sleep.turn_off(&mut sim, &mut lines).is_none(), "{lines:?}");
            assert_eq!(values(&mut sim), before);
            assert!(REQUESTS.iter().all(|&request| sim.read(request) == 0));
            assert_eq!(share(&mut sim, |sim| sim.rest(1_000_000)) > 80, left_on);
            nothing_wrong(&sim);
        }
    }

    #[test]
    fn a_gt_that_doesnt_sleep_is_left_as_it_was() {
        for (by_timers_only, said) in [(false, "By its timers it slept 0 of"), (true, "By its timers it slept 43")] {
            let mut sim = Sim::new();
            sim.sleepless = !by_timers_only;
            sim.sleeps_by_timers_only = by_timers_only;
            let before = values(&mut sim);
            let mut lines = Vec::new();
            assert!(turn_on(&mut sim, &platform(), &mut lines).is_none());
            let text = lines.join("\n");
            assert!(text.contains("the GT slept 0 of 200 ms, and is awake") && text.contains(said) && text.contains("as the firmware left it again"), "{text}");
            assert_eq!(values(&mut sim), before);
            nothing_wrong(&sim);
        }
    }

    #[test]
    fn a_register_that_never_takes_is_only_said() {
        let mut sim = Sim::new();
        sim.stubborn = GUC_MAX_IDLE_COUNT;
        let mut lines = Vec::new();
        let sleep = turn_on(&mut sim, &platform(), &mut lines).unwrap();
        let text = lines.join("\n");
        assert!(text.contains("Didn't take: 0xc3e4 is ") && text.contains("still knew what it was set to"), "{text}");
        assert!(sleep.turn_off(&mut sim, &mut lines).is_none());
        nothing_wrong(&sim);
    }

    #[test]
    fn a_gt_that_forgets_isnt_let_sleep() {
        let mut sim = Sim::new();
        sim.forgetful = true;
        let mut lines = Vec::new();
        assert!(turn_on(&mut sim, &platform(), &mut lines).is_none());
        let text = lines.join("\n");
        assert!(text.contains("had forgotten what it was set to") && text.contains("as the firmware left it again"), "{text}");
        // (The firmware's values are written back, and stay.)
        let after = values(&mut sim);
        assert_eq!((after[0], after[5], after[12]), (0, 0x19, 0x80));
        assert_eq!(share(&mut sim, |sim| sim.rest(1_000_000)), 0);
        nothing_wrong(&sim);
    }

    #[test]
    fn a_chip_that_doesnt_wake() {
        // From the start: nothing's written but what asks it to.
        let mut sim = Sim::new();
        sim.forcewake_dead = true;
        let mut lines = Vec::new();
        assert!(turn_on(&mut sim, &platform(), &mut lines).is_none());
        assert!(lines[0].contains("didn't wake") && lines[0].contains("Nothing was changed"), "{lines:?}");
        assert!(sim.wrote.iter().all(|register| REQUESTS.contains(register)));
        // One part doesn't: the others are let go again.
        let mut sim = Sim::new();
        sim.stubborn = REQUESTS[REQUESTS.len() - 1];
        let mut lines = Vec::new();
        assert!(turn_on(&mut sim, &platform(), &mut lines).is_none());
        assert!(lines[0].contains("Nothing was changed"), "{lines:?}");
        assert!(sim.wrote.iter().all(|register| REQUESTS.contains(register)));
        assert!(REQUESTS.iter().all(|&request| sim.read(request) & FORCEWAKE_KERNEL == 0));
        // Once it sleeps: it can't be put back, and it says so.
        let (mut sim, sleep) = sleeping();
        sim.forcewake_dead = true;
        let mut lines = Vec::new();
        let sleep = sleep.turn_off(&mut sim, &mut lines).unwrap();
        assert!(lines[0].contains("restart the computer"), "{lines:?}");
        // And later, if it does wake after all.
        sim.forcewake_dead = false;
        assert!(sleep.turn_off(&mut sim, &mut lines).is_none());
        nothing_wrong(&sim);
    }

    #[test]
    fn engines_work_between_naps() {
        let (mut sim, sleep) = sleeping();
        let mut lines = Vec::new();
        assert!(engine::try_out(&mut sim, ROOM, &mut lines), "{lines:#?}");
        assert!(share(&mut sim, |sim| sim.rest(1_000_000)) >= 99);
        let outcome = blit::run(&mut sim, ROOM, None);
        assert!(outcome.drew, "{:#?}", outcome.lines);
        assert!(share(&mut sim, |sim| sim.rest(1_000_000)) >= 99);

        // It sleeps between two jobs of the same engines, and while they
        // wait for some.
        let mut gt = Gt::start(&mut sim, ROOM, &[Kind::Render, Kind::Blitter], &mut Vec::new()).unwrap();
        let nothing = crate::vm::Vm::new(&mut sim).unwrap();
        for kind in [Kind::Render, Kind::Blitter, Kind::Render] {
            assert!(share(&mut sim, |sim| sim.rest(100_000)) >= 99);
            let context = gt.context(&mut sim, kind, nothing.pml4).unwrap();
            gt.run(&mut sim, context, Work::Commands(&[MI_NOOP]), 10_000).unwrap();
            gt.end(&mut sim, context);
        }
        assert!(share(&mut sim, |sim| sim.rest(100_000)) >= 99);
        assert!(gt.stop(&mut sim, &mut Vec::new()));
        nothing.free(&mut sim);
        assert!(share(&mut sim, |sim| sim.rest(100_000)) >= 99);
        assert!(sleep.turn_off(&mut sim, &mut Vec::new()).is_none());
        nothing_wrong(&sim);
    }

    #[test]
    fn a_stuck_batch_is_reset_from_a_nap_too() {
        let (mut sim, _sleep) = sleeping();
        let mut gt = Gt::start(&mut sim, ROOM, &[Kind::Render], &mut Vec::new()).unwrap();
        let nothing = crate::vm::Vm::new(&mut sim).unwrap();
        let context = gt.context(&mut sim, Kind::Render, nothing.pml4).unwrap();
        // (There's no batch there.)
        let stuck = gt.run(&mut sim, context, Work::Batch(0x1000), 10_000).unwrap_err();
        assert!(stuck.recovered, "{}", stuck.why);
        assert!(share(&mut sim, |sim| sim.rest(100_000)) >= 99);
        gt.run(&mut sim, context, Work::Commands(&[MI_NOOP]), 10_000).unwrap();
        assert!(gt.stop(&mut sim, &mut Vec::new()));
        nothing_wrong(&sim);
    }

    #[test]
    fn what_goes_wrong_in_a_nap_is_noticed() {
        // The engines forget what they were set to: no work is given to
        // them, and they can still be stopped.
        let (mut sim, _sleep) = sleeping();
        let mut gt = Gt::start(&mut sim, ROOM, &[Kind::Blitter], &mut Vec::new()).unwrap();
        let nothing = crate::vm::Vm::new(&mut sim).unwrap();
        let context = gt.context(&mut sim, Kind::Blitter, nothing.pml4).unwrap();
        sim.forgetful = true;
        sim.rest(1000);
        let runs = sim.runs;
        let stuck = gt.run(&mut sim, context, Work::Commands(&[MI_NOOP]), 10_000).unwrap_err();
        assert!(!stuck.recovered && stuck.why.contains("forgot what it was set to while the chip slept"), "{}", stuck.why);
        assert_eq!(sim.runs, runs);
        assert!(gt.stop(&mut sim, &mut Vec::new()));

        // The chip doesn't wake: nothing more is run, or given back.
        let (mut sim, _sleep) = sleeping();
        let mut gt = Gt::start(&mut sim, ROOM, &[Kind::Blitter], &mut Vec::new()).unwrap();
        let context = gt.context(&mut sim, Kind::Blitter, nothing.pml4).unwrap();
        sim.rest(1000);
        sim.forcewake_dead = true;
        let (runs, freed) = (sim.runs, sim.ram.freed);
        let stuck = gt.run(&mut sim, context, Work::Commands(&[MI_NOOP]), 10_000).unwrap_err();
        assert!(!stuck.recovered && stuck.why.contains("didn't wake"), "{}", stuck.why);
        gt.end(&mut sim, context);
        let mut lines = Vec::new();
        assert!(!gt.stop(&mut sim, &mut lines));
        assert!(lines[0].contains("restart the computer"), "{lines:?}");
        assert_eq!((sim.runs, sim.ram.freed), (runs, freed));
        nothing_wrong(&sim);
    }

    #[test]
    fn the_desktop_lets_it_sleep_between_pictures() {
        for interrupts in [true, false] {
            let (mut sim, sleep) = sleeping();
            sim.set_screen(320, 100);
            let (pci, shown) = (sim.pci(), sim.screen());
            let pages = (shown.pitch * shown.height).div_ceil(4096) as usize;
            let picture = sim.allocate(pages).unwrap();
            let mut lines = Vec::new();
            let good = screen::try_out(&mut sim, ROOM, &pci, &shown, picture, interrupts, &mut lines);
            assert!(good, "{lines:#?}");

            let mut desk = Desk::start(&mut sim, ROOM, &pci, &shown, picture, interrupts, &mut Vec::new()).unwrap();
            let slept = share(&mut sim, |sim| {
                for n in 0..60 {
                    sim.write_memory(picture + n * 4, n as u32);
                    desk.changed(Area { x1: 0, y1: 0, x2: 320, y2: 1 });
                    desk.show(sim).unwrap();
                    sim.rest(16_000);
                }
            });
            // (Awake for each copy, and as it wakes.)
            assert!((80..100).contains(&slept), "{slept}%");
            sim.rest(20_000);
            sim.micros();
            assert_eq!(sim.picture()[..60], (0..60).collect::<Vec<u32>>());
            // And without anything to show, all the time.
            assert!(share(&mut sim, |sim| (0..10).for_each(|_| {
                desk.show(sim).unwrap();
                sim.rest(100_000);
            })) >= 99);
            assert!(desk.stop(&mut sim, &mut Vec::new()));
            assert!(sleep.turn_off(&mut sim, &mut Vec::new()).is_none());
            nothing_wrong(&sim);
        }
    }

    #[test]
    fn the_simulator_sees_what_i915_never_does() {
        let mut sim = Sim::new();
        let domains = forcewake::all(0b101, 1);
        let seen = |sim: &mut Sim<CachedRam>, what: &str| {
            assert!(sim.errors.iter().any(|error| error.contains(what)), "{what}: {:#?}", sim.errors);
            sim.errors.clear();
        };
        // Asleep: not all of it was woken.
        forcewake::get_render_and_gt(&mut sim).unwrap();
        sim.write(RC6_THRESHOLD, 50_000);
        seen(&mut sim, "while some of it may be asleep");
        forcewake::put_render_and_gt(&mut sim);
        forcewake::get_each(&mut sim, &domains).unwrap();
        // Out of order.
        sim.write(POWER_GATING, 0x19F);
        seen(&mut sim, "before how long they must be idle is set");
        sim.write(RC_STATE, RC_STATE_RC6);
        seen(&mut sim, "RC_STATE set to 0x40000 with RC_CONTROL 0x0");
        park(&mut sim);
        seen(&mut sim, "RC6 turned on with register 0xa09c at 0x0");
        sim.write(RC6_THRESHOLD, 1);
        seen(&mut sim, "changed while RC6 is on");
        sim.write(RC_CONTROL, RC_CONTROL_TIMERS | RC_CONTROL_RC6);
        seen(&mut sim, "which i915 never does here");
        // Its registers can't be used till it says that it's awake.
        sim.write(RC_CONTROL, 0);
        settings(&crate::info::read_fuses(&mut sim, &platform())).iter().for_each(|&(register, value)| sim.write(register, value));
        sim.write(POWER_GATING, 0x19F);
        sim.errors.clear();
        park(&mut sim);
        nothing_wrong(&sim);
        forcewake::put_each(&mut sim, &domains);
        sim.rest(1000);
        sim.write(FORCEWAKE_GT, masked_enable(FORCEWAKE_KERNEL));
        assert_eq!(sim.read(RC_CONTROL), 0);
        while sim.read(FORCEWAKE_ACK_GT) & FORCEWAKE_KERNEL == 0 {}
        assert_eq!(sim.read(RC_CONTROL), RC_CONTROL_RC6);
        forcewake::put(&mut sim, Domain::Gt);
        // Work for a GT that's told to sleep.
        sim.sleeps = true;
        let mut gt = Gt::start(&mut sim, ROOM, &[Kind::Blitter], &mut Vec::new()).unwrap();
        let nothing = crate::vm::Vm::new(&mut sim).unwrap();
        let context = gt.context(&mut sim, Kind::Blitter, nothing.pml4).unwrap();
        nothing_wrong(&sim);
        sim.sleeps = false;
        let page = sim.allocate(1).unwrap();
        for (n, dword) in vec![MI_NOOP, MI_BATCH_BUFFER_END].into_iter().enumerate() {
            sim.write_memory(page + n as u64 * 4, dword);
        }
        forcewake::get_render_and_gt(&mut sim).unwrap();
        sim.write(RC_CONTROL, RC_CONTROL_RC6);
        sim.write(BLITTER_BASE + RING_EXECLIST_CONTROL, EXECLIST_LOAD);
        seen(&mut sim, "a context submitted while the GT is told to sleep");
        let _ = (gt.stop(&mut sim, &mut Vec::new()), context);
    }

    #[test]
    fn says_it_in_words() {
        assert_eq!(line(true, 987_654, 1_000_000), "The GT slept (RC6) 98.7% of 1.0 s (turned on by 'gpu sleep on')");
        assert_eq!(line(false, 0, 2_050_000), "The GT slept (RC6) 0.0% of 2.0 s (as the firmware left it; 'gpu sleep on' turns it on)");
        // The counter wraps.
        assert_eq!(slept(u32::MAX - 99, 100), 256);
        assert_eq!(mode(0, 0), "off");
        assert_eq!(mode(RC_CONTROL_RC6, 0), "allowed, but nothing sends it there");
    }
}
