//! Forcewake: keeping the GT's power domains awake while their registers are
//! used. Between jobs the GT sleeps (RC6), and its registers then read as 0
//! and ignore writes. The driver sets its bit in a domain's forcewake
//! register (a masked write) and waits for the domain to acknowledge it;
//! clearing the bit lets the domain sleep again. As i915 does
//! (`intel_uncore.c`), an acknowledgement that doesn't come within 50 ms is
//! kicked with a second "fallback" bit, up to ten times.

use alloc::vec::Vec;

use crate::Hardware;
use crate::regs::*;

/// A power domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    Render,
    Gt,
    /// Video decode engine n's.
    Video(u8),
    /// Video enhancement engine n's.
    VideoEnhance(u8),
}

impl Domain {
    fn registers(self) -> (u32, u32) {
        match self {
            Domain::Render => (FORCEWAKE_RENDER, FORCEWAKE_ACK_RENDER),
            Domain::Gt => (FORCEWAKE_GT, FORCEWAKE_ACK_GT),
            Domain::Video(n) => (forcewake_video(n), forcewake_ack_video(n)),
            Domain::VideoEnhance(n) => (forcewake_video_enhance(n), forcewake_ack_video_enhance(n)),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Domain::Render => "render",
            Domain::Gt => "GT",
            Domain::Video(0) => "video 0",
            Domain::Video(1) => "video 1",
            Domain::Video(2) => "video 2",
            Domain::Video(_) => "video",
            Domain::VideoEnhance(_) => "video enhancement",
        }
    }

    /// Its request and acknowledgement registers' values, untouched.
    pub fn peek(self, hw: &mut impl Hardware) -> (u32, u32) {
        let (set, ack) = self.registers();
        (hw.read(set), hw.read(ack))
    }
}

/// Which domain must be awake to use `register`, on Gen12 before Xe-HP
/// (Tiger Lake to Raptor Lake); `None` for registers that are always on
/// (the display's among them). i915's `__gen12_fw_ranges`.
pub fn domain_of(register: u32) -> Option<Domain> {
    use Domain::*;
    const RANGES: &[(u32, u32, Option<Domain>)] = &[
        (0x0, 0x1FFF, None),
        (0x2000, 0x26FF, Some(Render)),
        (0x2700, 0x27FF, Some(Gt)),
        (0x2800, 0x2AFF, Some(Render)),
        (0x2B00, 0x2FFF, Some(Gt)),
        (0x3000, 0x3FFF, Some(Render)),
        (0x4000, 0x51FF, Some(Gt)),
        (0x5200, 0x7FFF, Some(Render)),
        (0x8000, 0x813F, Some(Gt)),
        (0x8140, 0x815F, Some(Render)),
        (0x8160, 0x81FF, None),
        (0x8200, 0x82FF, Some(Gt)),
        (0x8300, 0x84FF, Some(Render)),
        (0x8500, 0x94CF, Some(Gt)),
        (0x94D0, 0x955F, Some(Render)),
        (0x9560, 0x97FF, None),
        (0x9800, 0xAFFF, Some(Gt)),
        (0xB000, 0xB3FF, Some(Render)),
        (0xB400, 0xCFFF, Some(Gt)),
        (0xD000, 0xD7FF, None),
        (0xD800, 0xD8FF, Some(Render)),
        (0xD900, 0xDBFF, Some(Gt)),
        (0xDC00, 0xEFFF, Some(Render)),
        (0xF000, 0x147FF, Some(Gt)),
        (0x14800, 0x1FFFF, Some(Render)),
        (0x20000, 0x20FFF, Some(Video(0))),
        (0x21000, 0x21FFF, Some(Video(2))),
        (0x22000, 0x23FFF, Some(Gt)),
        (0x24000, 0x2417F, None),
        (0x24180, 0x249FF, Some(Gt)),
        (0x24A00, 0x251FF, Some(Render)),
        (0x25200, 0x255FF, Some(Gt)),
        (0x25600, 0x2567F, Some(Video(0))),
        (0x25680, 0x259FF, Some(Video(2))),
        (0x25A00, 0x25A7F, Some(Video(0))),
        (0x25A80, 0x2FFFF, Some(Video(2))),
        (0x30000, 0x3FFFF, Some(Gt)),
        (0x40000, 0x1BFFFF, None),
        (0x1C0000, 0x1C3FFF, Some(Video(0))),
        (0x1C4000, 0x1C7FFF, None),
        (0x1C8000, 0x1CBFFF, Some(VideoEnhance(0))),
        (0x1CC000, 0x1CFFFF, Some(Video(0))),
        (0x1D0000, 0x1D3FFF, Some(Video(2))),
    ];
    RANGES.iter().find(|&&(start, end, _)| (start..=end).contains(&register)).and_then(|&(_, _, domain)| domain)
}

/// How a domain was woken.
#[derive(Clone, Copy, Debug)]
pub struct Woken {
    pub domain: Domain,
    /// How long the acknowledgement took.
    pub micros: u64,
    /// Whether it needed the fallback bit.
    pub fallback: bool,
}

/// Why a domain couldn't be woken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The acknowledgement register reads all ones: the chip isn't
    /// answering at all.
    NotAnswering,
    /// The acknowledgement was still set from before, and stayed set.
    StuckAwake(u32),
    /// No acknowledgement came, even with the fallback bit.
    NoAcknowledgement(u32),
}

fn wait_ack(hw: &mut impl Hardware, ack: u32, bit: u32, set: bool) -> bool {
    let (value, done) = hw.wait(ack, FORCEWAKE_TIMEOUT_US, |value| value == u32::MAX || (value & bit != 0) == set);
    done && value != u32::MAX
}

/// i915's fallback: toggle the fallback bit, hoping the domain's state
/// machine then delivers the acknowledgement that went missing.
fn kick(hw: &mut impl Hardware, domain: Domain, want_set: bool) -> bool {
    let (request, ack) = domain.registers();
    for pass in 1..=10u64 {
        wait_ack(hw, ack, FORCEWAKE_KERNEL_FALLBACK, false);
        hw.write(request, masked_enable(FORCEWAKE_KERNEL_FALLBACK));
        hw.delay(10 * pass);
        wait_ack(hw, ack, FORCEWAKE_KERNEL_FALLBACK, true);
        let seen = hw.read(ack) & FORCEWAKE_KERNEL != 0;
        hw.write(request, masked_disable(FORCEWAKE_KERNEL_FALLBACK));
        if seen == want_set {
            return true;
        }
    }
    false
}

/// Wakes `domain` and keeps it awake until [`put`].
pub fn get(hw: &mut impl Hardware, domain: Domain) -> Result<Woken, Problem> {
    let (request, ack) = domain.registers();
    let start = hw.micros();
    if hw.read(ack) == u32::MAX {
        return Err(Problem::NotAnswering);
    }
    let mut fallback = false;
    // A previous request must have been let go first.
    if !wait_ack(hw, ack, FORCEWAKE_KERNEL, false) {
        if !kick(hw, domain, false) {
            return Err(Problem::StuckAwake(hw.read(ack)));
        }
        fallback = true;
    }
    hw.write(request, masked_enable(FORCEWAKE_KERNEL));
    if !wait_ack(hw, ack, FORCEWAKE_KERNEL, true) {
        if !kick(hw, domain, true) {
            let value = hw.read(ack);
            hw.write(request, masked_disable(FORCEWAKE_KERNEL));
            return Err(if value == u32::MAX { Problem::NotAnswering } else { Problem::NoAcknowledgement(value) });
        }
        fallback = true;
    }
    Ok(Woken { domain, micros: hw.micros() - start, fallback })
}

/// Lets `domain` sleep again.
pub fn put(hw: &mut impl Hardware, domain: Domain) {
    let (request, _) = domain.registers();
    hw.write(request, masked_disable(FORCEWAKE_KERNEL));
}

/// Wakes the render and GT domains (the blitter, fuses, power and memory
/// settings are in these), or neither.
pub fn get_render_and_gt(hw: &mut impl Hardware) -> Result<[Woken; 2], (Domain, Problem)> {
    let gt = get(hw, Domain::Gt).map_err(|problem| (Domain::Gt, problem))?;
    match get(hw, Domain::Render) {
        Ok(render) => Ok([gt, render]),
        Err(problem) => {
            put(hw, Domain::Gt);
            Err((Domain::Render, problem))
        }
    }
}

pub fn put_render_and_gt(hw: &mut impl Hardware) {
    put(hw, Domain::Render);
    put(hw, Domain::Gt);
}

/// Every domain of a chip with the video decode and enhancement engines
/// `video` and `video_enhance` (bit n: engine n): i915's FORCEWAKE_ALL.
pub fn all(video: u8, video_enhance: u8) -> Vec<Domain> {
    let present = |mask: u8| (0..8).filter(move |n| mask & 1 << n != 0);
    [Domain::Gt, Domain::Render].into_iter().chain(present(video).map(Domain::Video)).chain(present(video_enhance).map(Domain::VideoEnhance)).collect()
}

/// Wakes all of `domains`, or none.
pub fn get_each(hw: &mut impl Hardware, domains: &[Domain]) -> Result<Vec<Woken>, (Domain, Problem)> {
    let mut woken = Vec::new();
    for (n, &domain) in domains.iter().enumerate() {
        match get(hw, domain) {
            Ok(how) => woken.push(how),
            Err(problem) => {
                put_each(hw, &domains[..n]);
                return Err((domain, problem));
            }
        }
    }
    Ok(woken)
}

pub fn put_each(hw: &mut impl Hardware, domains: &[Domain]) {
    domains.iter().rev().for_each(|&domain| put(hw, domain));
}

impl Problem {
    pub fn text(self) -> alloc::string::String {
        match self {
            Problem::NotAnswering => alloc::string::String::from("the chip isn't answering (its registers read all ones)"),
            Problem::StuckAwake(ack) => alloc::format!("its acknowledgement was stuck on from before ({ack:#010x})"),
            Problem::NoAcknowledgement(ack) => alloc::format!("it never acknowledged, even with the fallback bit ({ack:#010x})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Sim;

    #[test]
    fn domains_of_registers() {
        assert_eq!(domain_of(RPM_CONFIG0), None);
        assert_eq!(domain_of(EU_DISABLE), Some(Domain::Gt));
        assert_eq!(domain_of(RC_CONTROL), Some(Domain::Gt));
        assert_eq!(domain_of(pat_index(3)), Some(Domain::Gt));
        assert_eq!(domain_of(RENDER_BASE + RING_TAIL), Some(Domain::Render));
        assert_eq!(domain_of(BLITTER_BASE + RING_EXECLIST_CONTROL), Some(Domain::Gt));
        assert_eq!(domain_of(GDRST), Some(Domain::Gt));
        assert_eq!(domain_of(RPSTAT1), None);
        assert_eq!(domain_of(RP_STATE_CAP), None);
        assert_eq!(domain_of(PLANE_A_SURFACE), None);
        assert_eq!(domain_of(0x1C0000), Some(Domain::Video(0)));
    }

    #[test]
    fn wakes_and_sleeps() {
        let mut sim = Sim::new();
        let woken = get(&mut sim, Domain::Gt).unwrap();
        assert!(!woken.fallback);
        assert_eq!(sim.read(FORCEWAKE_ACK_GT) & FORCEWAKE_KERNEL, 1);
        put(&mut sim, Domain::Gt);
        assert_eq!(sim.read(FORCEWAKE_ACK_GT) & FORCEWAKE_KERNEL, 0);
    }

    #[test]
    fn a_missing_acknowledgement_is_kicked() {
        let mut sim = Sim::new();
        sim.forcewake_drops = 1;
        let woken = get(&mut sim, Domain::Render).unwrap();
        assert!(woken.fallback);
        put(&mut sim, Domain::Render);
    }

    #[test]
    fn gives_up_in_time() {
        let mut sim = Sim::new();
        sim.forcewake_dead = true;
        let start = sim.micros();
        assert!(matches!(get(&mut sim, Domain::Gt), Err(Problem::NoAcknowledgement(_))));
        // 50 ms, then ten kicks of at most 100 ms each.
        assert!(sim.micros() - start < 1_200_000);
        // Its request was taken back.
        assert_eq!(sim.read(FORCEWAKE_GT) & FORCEWAKE_KERNEL, 0);
    }

    #[test]
    fn a_chip_that_isnt_there() {
        let mut sim = Sim::new();
        sim.absent = true;
        assert_eq!(get(&mut sim, Domain::Gt).unwrap_err(), Problem::NotAnswering);
    }
}
