//! Motion. Everything on the desktop that moves does it on a spring: it
//! heads for where it should be, quickly at first, then eases in, maybe
//! overshooting a little, the way things move on a phone. A spring can be
//! sent somewhere new while it's still moving and carries on smoothly from
//! wherever it is, at whatever speed it had.
//!
//! The maths is fixed point (the kernel doesn't use floating point), and
//! springs are stepped a millisecond at a time from the timer, so they
//! move at the same speed however fast frames are drawn.

use crate::interrupts;

/// How a spring moves: how hard it pulls toward its target, and how much
/// it's held back.
#[derive(Clone, Copy)]
pub struct Feel {
    stiffness: i64,
    damping: i64,
}

/// Quick and smooth, settling in about a quarter of a second without
/// overshooting: for things fading or sliding in.
pub const SMOOTH: Feel = Feel { stiffness: 520, damping: 46 };
/// Quick, with the slightest overshoot: for things that grow.
pub const SNAPPY: Feel = Feel { stiffness: 460, damping: 36 };
/// Overshoots and settles, like something with a little weight: the
/// Dynamic Island, and dock icons hopping.
pub const BOUNCY: Feel = Feel { stiffness: 330, damping: 23 };

/// Fixed point: 1/65536 of a unit.
const ONE: i64 = 1 << 16;

#[derive(Clone, Copy)]
pub struct Spring {
    /// Where it is and where it's going, in 1/65536ths of a unit.
    value: i64,
    target: i64,
    /// In 1/65536ths of a unit per second.
    velocity: i64,
    feel: Feel,
    /// The timer tick it was last stepped to.
    last: u64,
}

impl Spring {
    /// A spring resting at `value`.
    pub fn new(value: i32, feel: Feel) -> Spring {
        Spring { value: value as i64 * ONE, target: value as i64 * ONE, velocity: 0, feel, last: interrupts::ticks() }
    }

    /// Where it is now, to the nearest unit.
    pub fn get(&self) -> i32 {
        ((self.value + ONE / 2).div_euclid(ONE)) as i32
    }

    pub fn target(&self) -> i32 {
        (self.target / ONE) as i32
    }

    /// Sends it toward `target`, from wherever it is now.
    pub fn set(&mut self, target: i32) {
        let target = target as i64 * ONE;
        if target != self.target {
            if !self.moving() {
                // It was resting, so its clock may be far behind.
                self.last = interrupts::ticks();
            }
            self.target = target;
        }
    }

    /// Puts it at `value` straight away, at rest.
    pub fn jump(&mut self, value: i32) {
        self.value = value as i64 * ONE;
        self.target = self.value;
        self.velocity = 0;
    }

    /// Gives it a push: `speed` units a second (negative is down).
    pub fn kick(&mut self, speed: i32) {
        if !self.moving() {
            self.last = interrupts::ticks();
        }
        self.velocity += speed as i64 * ONE;
    }

    pub fn moving(&self) -> bool {
        self.value != self.target || self.velocity != 0
    }

    /// Moves it on to now. Returns whether it moved. With the battery
    /// saver on it goes straight there: no frames drawn for the motion.
    pub fn step(&mut self) -> bool {
        let now = interrupts::ticks();
        if !self.moving() {
            self.last = now;
            return false;
        }
        if crate::energy::saver_active() {
            self.value = self.target;
            self.velocity = 0;
            self.last = now;
            return true;
        }
        // After a long pause (a slow frame), catch up by at most a tenth
        // of a second, so it never jumps.
        let elapsed = now.saturating_sub(self.last).min(100) * 1000 / interrupts::TIMER_HZ;
        self.last = now;
        for _ in 0..elapsed {
            let force = -self.feel.stiffness * (self.value - self.target) - self.feel.damping * self.velocity;
            self.velocity += force / 1000;
            self.value += self.velocity / 1000;
            // Close enough and slow enough: stop.
            if (self.value - self.target).abs() < ONE / 64 && self.velocity.abs() < ONE / 2 {
                self.value = self.target;
                self.velocity = 0;
                break;
            }
        }
        true
    }
}

/// `amount` (0-1000) of the way from `a` to `b`.
pub fn lerp(a: i32, b: i32, amount: i32) -> i32 {
    a + ((b - a) as i64 * amount as i64 / 1000) as i32
}
