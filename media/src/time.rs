//! Media time: [`Time`], a count of nanoseconds (what WebM counts in; MP4's
//! timescales convert exactly enough), and [`TimeRanges`], the sorted,
//! non-overlapping ranges that `buffered`, `seekable` and `played` return.
//!
//! The web's media APIs speak in seconds as doubles; the conversions are
//! here so the rest of the crate can compare times exactly.

use alloc::vec::Vec;

/// A media time or length in nanoseconds. [`Time::INFINITY`] stands for
/// +Infinity (a live stream's duration, the default append window's end).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default, Hash)]
pub struct Time(pub i64);

impl Time {
    pub const ZERO: Time = Time(0);
    pub const INFINITY: Time = Time(i64::MAX);
    pub const MICROSECOND: Time = Time(1_000);
    pub const MILLISECOND: Time = Time(1_000_000);
    pub const SECOND: Time = Time(1_000_000_000);

    pub const fn ns(ns: i64) -> Time {
        Time(ns)
    }

    pub const fn ms(ms: i64) -> Time {
        Time(ms * 1_000_000)
    }

    pub const fn secs(s: i64) -> Time {
        Time(s * 1_000_000_000)
    }

    /// `value` ticks of a clock running at `scale` ticks a second (an MP4
    /// timescale), rounded to the nearest nanosecond.
    pub fn from_ticks(value: i64, scale: u32) -> Time {
        if scale == 0 {
            return Time::ZERO;
        }
        let ns = (value as i128 * 1_000_000_000 + if value >= 0 { 1 } else { -1 } * (scale as i128 / 2))
            / scale as i128;
        Time(ns.clamp(i64::MIN as i128 + 1, i64::MAX as i128 - 1) as i64)
    }

    /// From seconds (a script's double). NaN gives None; +Infinity gives
    /// [`Time::INFINITY`].
    pub fn from_secs_f64(s: f64) -> Option<Time> {
        if s.is_nan() {
            return None;
        }
        if s >= 9.2e9 {
            return Some(Time::INFINITY);
        }
        if s <= -9.2e9 {
            return Some(Time(i64::MIN + 1));
        }
        Some(Time(round(s * 1e9)))
    }

    /// In seconds, for scripts: [`Time::INFINITY`] is +Infinity.
    pub fn as_secs_f64(self) -> f64 {
        if self == Time::INFINITY {
            f64::INFINITY
        } else {
            self.0 as f64 / 1e9
        }
    }

    pub fn is_infinite(self) -> bool {
        self == Time::INFINITY
    }

    pub fn max(self, other: Time) -> Time {
        if self >= other { self } else { other }
    }

    pub fn min(self, other: Time) -> Time {
        if self <= other { self } else { other }
    }

    /// Scales a length by a playback rate.
    pub fn scale(self, rate: f64) -> Time {
        if self.is_infinite() {
            return self;
        }
        Time(round(self.0 as f64 * rate))
    }
}

impl core::ops::Add for Time {
    type Output = Time;
    fn add(self, other: Time) -> Time {
        if self.is_infinite() || other.is_infinite() {
            return Time::INFINITY;
        }
        Time(self.0.saturating_add(other.0).min(i64::MAX - 1))
    }
}

impl core::ops::Sub for Time {
    type Output = Time;
    fn sub(self, other: Time) -> Time {
        if self.is_infinite() {
            return Time::INFINITY;
        }
        Time(self.0.saturating_sub(other.0))
    }
}

impl core::ops::AddAssign for Time {
    fn add_assign(&mut self, other: Time) {
        *self = *self + other;
    }
}

impl core::ops::Neg for Time {
    type Output = Time;
    fn neg(self) -> Time {
        Time(-self.0)
    }
}

/// Rounds half away from zero (core has no `f64::round` without std).
pub(crate) fn round(x: f64) -> i64 {
    if x >= 0.0 { (x + 0.5) as i64 } else { (x - 0.5) as i64 }
}

/// A media duration as HTML has it: unknown (NaN), a length, or +Infinity
/// (`Some(Time::INFINITY)`).
pub type Duration = Option<Time>;

/// Seconds for scripts: NaN when unknown.
pub fn duration_secs(d: Duration) -> f64 {
    match d {
        None => f64::NAN,
        Some(t) => t.as_secs_f64(),
    }
}

/// Sorted, non-overlapping, non-touching half-open ranges `[start, end)`,
/// as `TimeRanges` holds them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TimeRanges {
    ranges: Vec<(Time, Time)>,
}

impl TimeRanges {
    pub fn new() -> TimeRanges {
        TimeRanges { ranges: Vec::new() }
    }

    pub fn single(start: Time, end: Time) -> TimeRanges {
        let mut r = TimeRanges::new();
        r.add(start, end);
        r
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn start(&self, i: usize) -> Option<Time> {
        self.ranges.get(i).map(|r| r.0)
    }

    pub fn end(&self, i: usize) -> Option<Time> {
        self.ranges.get(i).map(|r| r.1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (Time, Time)> + '_ {
        self.ranges.iter().copied()
    }

    /// The last range's end (the highest end time), if any.
    pub fn last_end(&self) -> Option<Time> {
        self.ranges.last().map(|r| r.1)
    }

    pub fn first_start(&self) -> Option<Time> {
        self.ranges.first().map(|r| r.0)
    }

    /// Adds `[start, end)`, merging it with ranges it overlaps or touches.
    pub fn add(&mut self, start: Time, end: Time) {
        if end <= start {
            return;
        }
        let (mut s, mut e) = (start, end);
        let mut i = 0;
        let mut out = Vec::with_capacity(self.ranges.len() + 1);
        while i < self.ranges.len() && self.ranges[i].1 < s {
            out.push(self.ranges[i]);
            i += 1;
        }
        while i < self.ranges.len() && self.ranges[i].0 <= e {
            s = s.min(self.ranges[i].0);
            e = e.max(self.ranges[i].1);
            i += 1;
        }
        out.push((s, e));
        out.extend_from_slice(&self.ranges[i..]);
        self.ranges = out;
    }

    /// Adds a range that starts at or after every range already here (the
    /// fast path for building ranges from sorted frames). `gap` is how far
    /// apart two ranges may be and still count as one.
    pub(crate) fn push_sorted(&mut self, start: Time, end: Time, gap: Time) {
        if end <= start {
            return;
        }
        if let Some(last) = self.ranges.last_mut()
            && start <= last.1 + gap {
                if end > last.1 {
                    last.1 = end;
                }
                if start < last.0 {
                    last.0 = start;
                }
                return;
            }
        self.ranges.push((start, end));
    }

    pub fn intersection(&self, other: &TimeRanges) -> TimeRanges {
        let mut out = TimeRanges::new();
        let (mut i, mut j) = (0, 0);
        while i < self.ranges.len() && j < other.ranges.len() {
            let (a0, a1) = self.ranges[i];
            let (b0, b1) = other.ranges[j];
            let s = a0.max(b0);
            let e = a1.min(b1);
            if s < e {
                out.ranges.push((s, e));
            }
            if a1 < b1 { i += 1 } else { j += 1 }
        }
        out
    }

    pub fn union(&self, other: &TimeRanges) -> TimeRanges {
        let mut out = self.clone();
        for &(s, e) in &other.ranges {
            out.add(s, e);
        }
        out
    }

    /// The range holding `t` with its end included (`start <= t <= end`),
    /// as MSE's "contains the current playback position" reads.
    pub fn find(&self, t: Time) -> Option<(Time, Time)> {
        self.ranges.iter().copied().find(|&(s, e)| s <= t && t <= e)
    }

    pub fn contains(&self, t: Time) -> bool {
        self.find(t).is_some()
    }

    /// Moves the last range's end to `end` (MSE's "set the end time on the
    /// last range to highest end time" once the stream has ended).
    pub(crate) fn extend_last(&mut self, end: Time) {
        if let Some(last) = self.ranges.last_mut()
            && end > last.1 {
                last.1 = end;
            }
    }

    /// The position in these ranges nearest to `t` (for seeking to a time
    /// that isn't seekable); ties go to the earlier one.
    pub fn nearest(&self, t: Time) -> Option<Time> {
        let mut best: Option<(Time, Time)> = None;
        for &(s, e) in &self.ranges {
            let p = if t < s { s } else if t > e { e } else { t };
            let d = if p > t { p - t } else { t - p };
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((p, d));
            }
        }
        best.map(|b| b.0)
    }

    /// In seconds, for scripts.
    pub fn to_secs(&self) -> Vec<(f64, f64)> {
        self.ranges.iter().map(|&(s, e)| (s.as_secs_f64(), e.as_secs_f64())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(v: &[(i64, i64)]) -> TimeRanges {
        let mut t = TimeRanges::new();
        for &(s, e) in v {
            t.add(Time::ms(s), Time::ms(e));
        }
        t
    }

    #[test]
    fn add_merges() {
        let t = r(&[(0, 10), (20, 30), (10, 15), (40, 50), (25, 41)]);
        assert_eq!(t.iter().collect::<Vec<_>>(), [(Time::ms(0), Time::ms(15)), (Time::ms(20), Time::ms(50))]);
    }

    #[test]
    fn intersect() {
        let a = r(&[(0, 10), (20, 30)]);
        let b = r(&[(5, 25)]);
        assert_eq!(a.intersection(&b), r(&[(5, 10), (20, 25)]));
        assert_eq!(a.union(&b), r(&[(0, 30)]));
    }

    #[test]
    fn nearest_and_ticks() {
        let a = r(&[(0, 10), (20, 30)]);
        assert_eq!(a.nearest(Time::ms(14)), Some(Time::ms(10)));
        assert_eq!(a.nearest(Time::ms(16)), Some(Time::ms(20)));
        assert_eq!(a.nearest(Time::ms(25)), Some(Time::ms(25)));
        assert_eq!(Time::from_ticks(1001, 30000), Time(33_366_667));
        assert_eq!(Time::from_ticks(-312, 48000), Time(-6_500_000));
        assert_eq!(Time::from_secs_f64(1.5), Some(Time::ms(1500)));
        assert_eq!(Time::from_secs_f64(f64::INFINITY), Some(Time::INFINITY));
    }
}
