//! Sound for Linux programs: ALSA's kernel interface, the device files
//! alsa-lib (and through it `aplay`, `speaker-test`, Wine) talks to.
//! `/dev/snd/controlC0` says what card there is; `/dev/snd/pcmC0D0p` plays.
//! What a program plays goes into Genesis's mixer (see audio.rs) as its own
//! queue, converted to 16 bits and resampled to the mixer's 48 kHz, so
//! several programs play at once with no mixing of their own.
//!
//! A stream is set up as Linux's is: the program narrows down what it
//! wants (HW_REFINE) by the rules Linux's sound core applies, ported here
//! (sound/core/pcm_native.c, pcm_lib.c), then fixes it (HW_PARAMS). Then
//! PREPARE, writes (WRITEI_FRAMES, or into the buffer it maps and moves
//! its pointer with SYNC_PTR), START (or the start threshold), and DRAIN
//! or DROP. Where the card is playing (the "hardware pointer") is what the
//! mixer says is still to be heard. The status and control pages aren't
//! mapped: alsa-lib then asks for them with SYNC_PTR, as it's made to.
//!
//! Playback only: there's no recording yet.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use crate::sync::Mutex;
use super::memfd::SharedMemory;
use super::pipes::Waiting;
use super::{EAGAIN, EBUSY, EFAULT, EINTR, EINVAL, ENOENT, ENOMEM, ENOSYS, ENOTTY, EPIPE, ERESTART, Errno, get, put, signals};
use crate::{audio, interrupts, scheduler, usercopy};

const ENXIO: Errno = 6;
const EBADFD: Errno = 77;

/// The device files, and what `stat` says they are (major 116, ALSA's).
pub const CONTROL: &str = "/dev/snd/controlC0";
pub const PLAYBACK: &str = "/dev/snd/pcmC0D0p";
pub const CONTROL_DEVICE: u64 = 116 << 8;
pub const PLAYBACK_DEVICE: u64 = (116 << 8) | 16;

/// Whether there's a card to play on: without one there's no /dev/snd.
pub fn present() -> bool {
    audio::description().is_some()
}

/// The names in /dev/snd.
pub fn names() -> [&'static str; 2] {
    ["controlC0", "pcmC0D0p"]
}

// The card, as alsa-lib is told of it. Its driver's name picks the card's
// settings in alsa-lib's configuration (/usr/share/alsa/cards): with none
// for it, "default" is the card itself through `plug` (formats, rates and
// channels converted in the program), not through `dmix`, which mixes in
// the program with shared memory: Genesis's mixer does that.
const CARD_ID: &[u8] = b"Genesis";
const CARD_DRIVER: &[u8] = b"Genesis";
const CARD_NAME: &[u8] = b"Genesis sound";
const PCM_NAME: &[u8] = b"Genesis sound";

// ALSA's numbers (include/uapi/sound/asound.h).
const PCM_VERSION: u32 = 0x0002_0012; // 2.0.18
const CTL_VERSION: u32 = 0x0002_000A; // 2.0.10

const OPEN: u32 = 0;
const SETUP: u32 = 1;
const PREPARED: u32 = 2;
const RUNNING: u32 = 3;
const XRUN: u32 = 4;
const DRAINING: u32 = 5;

const ACCESS_MMAP_INTERLEAVED: u32 = 0;
const ACCESS_RW_INTERLEAVED: u32 = 3;

const FORMAT_S16_LE: u32 = 2;
const FORMAT_S24_LE: u32 = 6;
const FORMAT_S32_LE: u32 = 10;
const FORMAT_FLOAT_LE: u32 = 14;
const FORMAT_S24_3LE: u32 = 32;
/// The formats played (S16_LE first: what a program that doesn't say gets).
const FORMATS: u64 = 1 << FORMAT_S16_LE | 1 << FORMAT_S24_LE | 1 << FORMAT_S32_LE | 1 << FORMAT_FLOAT_LE | 1 << FORMAT_S24_3LE;
const FORMAT_LAST: u32 = 52;

const SUBFORMAT_STD: u32 = 0;
const SUBFORMAT_MSBITS_MAX: u32 = 1;

const INFO_MMAP: u32 = 0x1;
const INFO_MMAP_VALID: u32 = 0x2;
const INFO_INTERLEAVED: u32 = 0x100;
const INFO_BLOCK_TRANSFER: u32 = 0x1_0000;
const INFO: u32 = INFO_MMAP | INFO_MMAP_VALID | INFO_INTERLEAVED | INFO_BLOCK_TRANSFER;

// The parameters: three masks, then intervals from 8 on.
const ACCESS: usize = 0;
const FORMAT: usize = 1;
const SUBFORMAT: usize = 2;
const SAMPLE_BITS: usize = 8;
const FRAME_BITS: usize = 9;
const CHANNELS: usize = 10;
const RATE: usize = 11;
const PERIOD_TIME: usize = 12;
const PERIOD_SIZE: usize = 13;
const PERIOD_BYTES: usize = 14;
const PERIODS: usize = 15;
const BUFFER_TIME: usize = 16;
const BUFFER_SIZE: usize = 17;
const BUFFER_BYTES: usize = 18;
const TICK_TIME: usize = 19;

// The "hardware": what Genesis's mixer takes, by Linux's limits.
const CHANNELS_MIN: u32 = 1;
const CHANNELS_MAX: u32 = 2;
const RATE_MIN: u32 = 8000;
const RATE_MAX: u32 = 192_000;
const PERIOD_BYTES_MIN: u32 = 64;
const PERIOD_BYTES_MAX: u32 = 512 * 1024;
const PERIODS_MIN: u32 = 2;
const PERIODS_MAX: u32 = 1024;
const BUFFER_BYTES_MAX: u32 = 1024 * 1024;

/// The shortest buffer, in microseconds: twice what the mixer writes
/// ahead of the card, and a little. What's written is queued in the mixer
/// until it's heard, and the mixer takes up to its lead at once: with a
/// buffer of two periods, half of it must cover that, or there are gaps.
fn buffer_time_min() -> u32 {
    (2 * audio::lead_ms() as u32 + 20) * 1000
}

// The mmap offsets of the status and control pages (old and new).
const MMAP_STATUS_AND_CONTROL: [u64; 4] = [0x8000_0000, 0x8100_0000, 0x8200_0000, 0x8300_0000];

const SYNC_PTR_HWSYNC: u32 = 1;
const SYNC_PTR_APPL: u32 = 2;
const SYNC_PTR_AVAIL_MIN: u32 = 4;

// The ioctls: 'A' for a stream, 'U' for the card. Sizes as on x86-64.
const PCM_PVERSION: u64 = 0x8004_4100;
const PCM_INFO: u64 = 0x8120_4101;
const PCM_TSTAMP: u64 = 0x4004_4102;
const PCM_TTSTAMP: u64 = 0x4004_4103;
const PCM_USER_PVERSION: u64 = 0x4004_4104;
const PCM_HW_REFINE: u64 = 0xC260_4110;
const PCM_HW_PARAMS: u64 = 0xC260_4111;
const PCM_HW_FREE: u64 = 0x4112;
const PCM_SW_PARAMS: u64 = 0xC088_4113;
const PCM_STATUS: u64 = 0x8098_4120;
const PCM_DELAY: u64 = 0x8008_4121;
const PCM_HWSYNC: u64 = 0x4122;
const PCM_SYNC_PTR: u64 = 0xC088_4123;
const PCM_STATUS_EXT: u64 = 0xC098_4124;
const PCM_CHANNEL_INFO: u64 = 0x8018_4132;
const PCM_PREPARE: u64 = 0x4140;
const PCM_RESET: u64 = 0x4141;
const PCM_START: u64 = 0x4142;
const PCM_DROP: u64 = 0x4143;
const PCM_DRAIN: u64 = 0x4144;
const PCM_PAUSE: u64 = 0x4004_4145;
const PCM_REWIND: u64 = 0x4008_4146;
const PCM_RESUME: u64 = 0x4147;
const PCM_XRUN: u64 = 0x4148;
const PCM_FORWARD: u64 = 0x4008_4149;
const PCM_WRITEI_FRAMES: u64 = 0x4018_4150;
const PCM_READI_FRAMES: u64 = 0x8018_4151;

const CTL_PVERSION: u64 = 0x8004_5500;
const CTL_CARD_INFO: u64 = 0x8178_5501;
const CTL_ELEM_LIST: u64 = 0xC050_5510;
const CTL_SUBSCRIBE_EVENTS: u64 = 0xC004_5516;
const CTL_HWDEP_NEXT_DEVICE: u64 = 0xC004_5520;
const CTL_PCM_NEXT_DEVICE: u64 = 0x8004_5530;
const CTL_PCM_INFO: u64 = 0xC120_5531;
const CTL_PCM_PREFER_SUBDEVICE: u64 = 0x4004_5532;
const CTL_RAWMIDI_NEXT_DEVICE: u64 = 0xC004_5540;
const CTL_UMP_NEXT_DEVICE: u64 = 0xC004_5543;
const CTL_POWER_STATE: u64 = 0x8004_55D1;

// The structures, as asound.h lays them out on x86-64.

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
struct Mask {
    bits: [u32; 8],
}

/// An interval of values: `flags` holds openmin, openmax, integer, empty
/// (C's bit-fields, first in the lowest bit).
#[derive(Clone, Copy)]
#[repr(C)]
struct Interval {
    min: u32,
    max: u32,
    flags: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct HwParams {
    flags: u32,
    masks: [Mask; 3],
    mres: [Mask; 5],
    intervals: [Interval; 12],
    ires: [Interval; 9],
    rmask: u32,
    cmask: u32,
    info: u32,
    msbits: u32,
    rate_num: u32,
    rate_den: u32,
    fifo_size: u64,
    sync: [u8; 16],
    reserved: [u8; 48],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct SwParams {
    tstamp_mode: i32,
    period_step: u32,
    sleep_min: u32,
    avail_min: u64,
    xfer_align: u64,
    start_threshold: u64,
    stop_threshold: u64,
    silence_threshold: u64,
    silence_size: u64,
    boundary: u64,
    proto: u32,
    tstamp_type: u32,
    reserved: [u8; 56],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Status {
    state: u32,
    pad1: u32,
    trigger_tstamp: [i64; 2],
    tstamp: [i64; 2],
    appl_ptr: u64,
    hw_ptr: u64,
    delay: i64,
    avail: u64,
    avail_max: u64,
    overrange: u64,
    suspended_state: u32,
    audio_tstamp_data: u32,
    audio_tstamp: [i64; 2],
    driver_tstamp: [i64; 2],
    audio_tstamp_accuracy: u32,
    reserved: [u8; 20],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct SyncPtr {
    flags: u32,
    pad1: u32,
    // The status (64 bytes kept for it).
    state: u32,
    pad2: u32,
    hw_ptr: u64,
    tstamp: [i64; 2],
    suspended_state: u32,
    pad3: u32,
    audio_tstamp: [i64; 2],
    status_rest: [u8; 8],
    // The control (64 bytes).
    appl_ptr: u64,
    avail_min: u64,
    control_rest: [u8; 48],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct PcmInfo {
    device: u32,
    subdevice: u32,
    stream: i32,
    card: i32,
    id: [u8; 64],
    name: [u8; 80],
    subname: [u8; 32],
    dev_class: i32,
    dev_subclass: i32,
    subdevices_count: u32,
    subdevices_avail: u32,
    pad1: [u8; 16],
    reserved: [u8; 64],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct CardInfo {
    card: i32,
    pad: i32,
    id: [u8; 16],
    driver: [u8; 16],
    name: [u8; 32],
    longname: [u8; 80],
    reserved: [u8; 16],
    mixername: [u8; 80],
    components: [u8; 128],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct ElemList {
    offset: u32,
    space: u32,
    used: u32,
    count: u32,
    pids: u64,
    reserved: [u8; 56],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct ChannelInfo {
    channel: u32,
    pad: u32,
    offset: i64,
    first: u32,
    step: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Xferi {
    result: i64,
    buf: u64,
    frames: u64,
}

const _: () = assert!(size_of::<HwParams>() == 608 && size_of::<SwParams>() == 136 && size_of::<Status>() == 152);
const _: () = assert!(size_of::<SyncPtr>() == 136 && size_of::<PcmInfo>() == 288 && size_of::<CardInfo>() == 376);
const _: () = assert!(size_of::<ElemList>() == 80 && size_of::<ChannelInfo>() == 24 && size_of::<Xferi>() == 24);

/// Zeros, for the structures above (all plain numbers and bytes).
fn zeroed<T: Copy>() -> T {
    unsafe { core::mem::zeroed() }
}

/// `text` into a C string field.
fn fill(field: &mut [u8], text: &[u8]) {
    let count = text.len().min(field.len() - 1);
    field[..count].copy_from_slice(&text[..count]);
}

// Masks and intervals, as include/sound/pcm_params.h and pcm_lib.c have
// them.

impl Mask {
    fn any() -> Mask {
        Mask { bits: [!0; 8] }
    }

    fn none() -> Mask {
        Mask { bits: [0; 8] }
    }

    fn of(bits: u64) -> Mask {
        let mut mask = Mask::none();
        mask.bits[0] = bits as u32;
        mask.bits[1] = (bits >> 32) as u32;
        mask
    }

    fn test(&self, bit: u32) -> bool {
        bit < 256 && self.bits[bit as usize / 32] & (1 << (bit % 32)) != 0
    }

    fn set(&mut self, bit: u32) {
        self.bits[bit as usize / 32] |= 1 << (bit % 32);
    }

    fn reset(&mut self, bit: u32) {
        self.bits[bit as usize / 32] &= !(1 << (bit % 32));
    }

    fn is_empty(&self) -> bool {
        self.bits.iter().all(|&word| word == 0)
    }

    fn single(&self) -> bool {
        self.bits.iter().map(|word| word.count_ones()).sum::<u32>() == 1
    }

    fn min(&self) -> u32 {
        (0..256).find(|&bit| self.test(bit)).unwrap_or(0)
    }

    fn max(&self) -> u32 {
        (0..256).rev().find(|&bit| self.test(bit)).unwrap_or(0)
    }

    /// Keeps what's in `other` too: whether that changed it (EINVAL if
    /// nothing's left).
    fn refine(&mut self, other: &Mask) -> Result<bool, Errno> {
        let old = *self;
        for (word, &with) in self.bits.iter_mut().zip(&other.bits) {
            *word &= with;
        }
        if self.is_empty() {
            return Err(EINVAL);
        }
        Ok(*self != old)
    }

    fn refine_first(&mut self) -> bool {
        if self.single() {
            return false;
        }
        let first = self.min();
        *self = Mask::none();
        self.set(first);
        true
    }

    fn refine_last(&mut self) -> bool {
        if self.single() {
            return false;
        }
        let last = self.max();
        *self = Mask::none();
        self.set(last);
        true
    }
}

const OPENMIN: u32 = 1;
const OPENMAX: u32 = 2;
const INTEGER: u32 = 4;
const EMPTY: u32 = 8;

impl Interval {
    fn any() -> Interval {
        Interval { min: 0, max: u32::MAX, flags: 0 }
    }

    fn none() -> Interval {
        Interval { min: 0, max: 0, flags: EMPTY }
    }

    fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    fn put(&mut self, flag: u32, on: bool) {
        self.flags = if on { self.flags | flag } else { self.flags & !flag };
    }

    fn is_empty(&self) -> bool {
        self.has(EMPTY)
    }

    fn check_empty(&self) -> bool {
        self.min > self.max || (self.min == self.max && (self.has(OPENMIN) || self.has(OPENMAX)))
    }

    fn single(&self) -> bool {
        self.min == self.max || (self.min.checked_add(1) == Some(self.max) && (self.has(OPENMIN) || self.has(OPENMAX)))
    }

    fn value(&self) -> u32 {
        if self.has(OPENMIN) && !self.has(OPENMAX) { self.max } else { self.min }
    }

    /// Narrows it to `v` too: whether that changed it (EINVAL if nothing's
    /// left). (`snd_interval_refine`.)
    fn refine(&mut self, v: &Interval) -> Result<bool, Errno> {
        if self.is_empty() {
            return Err(EINVAL);
        }
        let mut changed = false;
        if self.min < v.min {
            self.min = v.min;
            self.put(OPENMIN, v.has(OPENMIN));
            changed = true;
        } else if self.min == v.min && !self.has(OPENMIN) && v.has(OPENMIN) {
            self.put(OPENMIN, true);
            changed = true;
        }
        if self.max > v.max {
            self.max = v.max;
            self.put(OPENMAX, v.has(OPENMAX));
            changed = true;
        } else if self.max == v.max && !self.has(OPENMAX) && v.has(OPENMAX) {
            self.put(OPENMAX, true);
            changed = true;
        }
        if !self.has(INTEGER) && v.has(INTEGER) {
            self.put(INTEGER, true);
            changed = true;
        }
        if self.has(INTEGER) {
            if self.has(OPENMIN) {
                self.min = self.min.wrapping_add(1);
                self.put(OPENMIN, false);
            }
            if self.has(OPENMAX) {
                self.max = self.max.wrapping_sub(1);
                self.put(OPENMAX, false);
            }
        } else if !self.has(OPENMIN) && !self.has(OPENMAX) && self.min == self.max {
            self.put(INTEGER, true);
        }
        if self.check_empty() {
            *self = Interval::none();
            return Err(EINVAL);
        }
        Ok(changed)
    }

    fn refine_first(&mut self) -> Result<bool, Errno> {
        if self.is_empty() {
            return Err(EINVAL);
        }
        if self.single() {
            return Ok(false);
        }
        let last_max = self.max;
        self.max = self.min;
        if self.has(OPENMIN) {
            self.max += 1;
        }
        let open = self.has(OPENMAX) && self.max >= last_max;
        self.put(OPENMAX, open);
        Ok(true)
    }

    fn refine_last(&mut self) -> Result<bool, Errno> {
        if self.is_empty() {
            return Err(EINVAL);
        }
        if self.single() {
            return Ok(false);
        }
        let last_min = self.min;
        self.min = self.max;
        if self.has(OPENMAX) {
            self.min -= 1;
        }
        let open = self.has(OPENMIN) && self.min <= last_min;
        self.put(OPENMIN, open);
        Ok(true)
    }

    fn set_integer(&mut self) {
        self.put(INTEGER, true);
    }

    fn min_max(min: u32, max: u32) -> Interval {
        Interval { min, max, flags: 0 }
    }
}

fn div32(a: u32, b: u32) -> (u32, u32) {
    if b == 0 { (u32::MAX, 0) } else { (a / b, a % b) }
}

fn mul(a: u32, b: u32) -> u32 {
    a.checked_mul(b).unwrap_or(u32::MAX)
}

fn muldiv32(a: u32, b: u32, c: u32) -> (u32, u32) {
    if c == 0 {
        return (u32::MAX, 0);
    }
    let n = a as u64 * b as u64;
    let (q, r) = (n / c as u64, (n % c as u64) as u32);
    if q >= u32::MAX as u64 { (u32::MAX, 0) } else { (q as u32, r) }
}

fn interval_mul(a: &Interval, b: &Interval) -> Interval {
    if a.is_empty() || b.is_empty() {
        return Interval::none();
    }
    let mut c = Interval { min: mul(a.min, b.min), max: mul(a.max, b.max), flags: 0 };
    c.put(OPENMIN, a.has(OPENMIN) || b.has(OPENMIN));
    c.put(OPENMAX, a.has(OPENMAX) || b.has(OPENMAX));
    c.put(INTEGER, a.has(INTEGER) && b.has(INTEGER));
    c
}

fn interval_div(a: &Interval, b: &Interval) -> Interval {
    if a.is_empty() || b.is_empty() {
        return Interval::none();
    }
    let (min, r) = div32(a.min, b.max);
    let mut c = Interval { min, max: 0, flags: 0 };
    c.put(OPENMIN, r != 0 || a.has(OPENMIN) || b.has(OPENMAX));
    if b.min > 0 {
        let (max, r) = div32(a.max, b.min);
        c.max = max;
        if r != 0 {
            c.max = c.max.wrapping_add(1);
            c.put(OPENMAX, true);
        } else {
            c.put(OPENMAX, a.has(OPENMAX) || b.has(OPENMIN));
        }
    } else {
        c.max = u32::MAX;
    }
    c
}

/// a × b / k.
fn interval_muldivk(a: &Interval, b: &Interval, k: u32) -> Interval {
    if a.is_empty() || b.is_empty() {
        return Interval::none();
    }
    let (min, r) = muldiv32(a.min, b.min, k);
    let mut c = Interval { min, max: 0, flags: 0 };
    c.put(OPENMIN, r != 0 || a.has(OPENMIN) || b.has(OPENMIN));
    let (max, r) = muldiv32(a.max, b.max, k);
    c.max = max;
    if r != 0 {
        c.max = c.max.wrapping_add(1);
        c.put(OPENMAX, true);
    } else {
        c.put(OPENMAX, a.has(OPENMAX) || b.has(OPENMAX));
    }
    c
}

/// a × k / b.
fn interval_mulkdiv(a: &Interval, k: u32, b: &Interval) -> Interval {
    if a.is_empty() || b.is_empty() {
        return Interval::none();
    }
    let (min, r) = muldiv32(a.min, k, b.max);
    let mut c = Interval { min, max: 0, flags: 0 };
    c.put(OPENMIN, r != 0 || a.has(OPENMIN) || b.has(OPENMAX));
    if b.min > 0 {
        let (max, r) = muldiv32(a.max, k, b.min);
        c.max = max;
        if r != 0 {
            c.max = c.max.wrapping_add(1);
            c.put(OPENMAX, true);
        } else {
            c.put(OPENMAX, a.has(OPENMAX) || b.has(OPENMIN));
        }
    } else {
        c.max = u32::MAX;
    }
    c
}

/// Bits a sample of `format` takes, with what's unused (none for formats
/// with no fixed size). (`snd_pcm_format_physical_width`.)
fn physical_width(format: u32) -> u32 {
    match format {
        0 | 1 | 20 | 21 | 45 | 47 | 48 => 8,
        2..=5 | 49 | 51 => 16,
        6..=19 | 25..=28 | 50 | 52 => if matches!(format, 16 | 17) { 64 } else { 32 },
        22 => 4,
        32..=43 => 24,
        44 => 3,
        46 => 5,
        _ => 0,
    }
}

/// Bits of a sample that count. (`snd_pcm_format_width`.)
fn width(format: u32) -> u32 {
    match format {
        6..=9 | 32..=35 => 24,
        25..=28 | 36..=39 => 20,
        40..=43 => 18,
        _ => physical_width(format),
    }
}

/// Integer samples (not floats, nor compressed). (`snd_pcm_format_linear`.)
fn linear(format: u32) -> bool {
    matches!(format, 0..=13 | 25..=28 | 32..=43 | 48..=52)
}

// The rules between parameters (`snd_pcm_hw_constraints_init`, then what
// `snd_pcm_hw_constraints_complete` adds for this card).

#[derive(Clone, Copy)]
enum Rule {
    /// The formats whose size is a sample's size.
    Format,
    /// A sample's size from the formats.
    SampleBits,
    Mul(usize, usize),
    Div(usize, usize),
    /// a × k / b
    MulKDiv(usize, u32, usize),
    /// a × b / k
    MulDivK(usize, usize, u32),
    BufferBytesMax,
    Subformats,
}

/// (what it changes (none for the subformats), the rule, what it's worked
/// out from)
const RULES: [(Option<usize>, Rule, &[usize]); 22] = [
    (Some(FORMAT), Rule::Format, &[SAMPLE_BITS]),
    (Some(SAMPLE_BITS), Rule::SampleBits, &[FORMAT, SAMPLE_BITS]),
    (Some(SAMPLE_BITS), Rule::Div(FRAME_BITS, CHANNELS), &[FRAME_BITS, CHANNELS]),
    (Some(FRAME_BITS), Rule::Mul(SAMPLE_BITS, CHANNELS), &[SAMPLE_BITS, CHANNELS]),
    (Some(FRAME_BITS), Rule::MulKDiv(PERIOD_BYTES, 8, PERIOD_SIZE), &[PERIOD_BYTES, PERIOD_SIZE]),
    (Some(FRAME_BITS), Rule::MulKDiv(BUFFER_BYTES, 8, BUFFER_SIZE), &[BUFFER_BYTES, BUFFER_SIZE]),
    (Some(CHANNELS), Rule::Div(FRAME_BITS, SAMPLE_BITS), &[FRAME_BITS, SAMPLE_BITS]),
    (Some(RATE), Rule::MulKDiv(PERIOD_SIZE, 1_000_000, PERIOD_TIME), &[PERIOD_SIZE, PERIOD_TIME]),
    (Some(RATE), Rule::MulKDiv(BUFFER_SIZE, 1_000_000, BUFFER_TIME), &[BUFFER_SIZE, BUFFER_TIME]),
    (Some(PERIODS), Rule::Div(BUFFER_SIZE, PERIOD_SIZE), &[BUFFER_SIZE, PERIOD_SIZE]),
    (Some(PERIOD_SIZE), Rule::Div(BUFFER_SIZE, PERIODS), &[BUFFER_SIZE, PERIODS]),
    (Some(PERIOD_SIZE), Rule::MulKDiv(PERIOD_BYTES, 8, FRAME_BITS), &[PERIOD_BYTES, FRAME_BITS]),
    (Some(PERIOD_SIZE), Rule::MulDivK(PERIOD_TIME, RATE, 1_000_000), &[PERIOD_TIME, RATE]),
    (Some(BUFFER_SIZE), Rule::Mul(PERIOD_SIZE, PERIODS), &[PERIOD_SIZE, PERIODS]),
    (Some(BUFFER_SIZE), Rule::MulKDiv(BUFFER_BYTES, 8, FRAME_BITS), &[BUFFER_BYTES, FRAME_BITS]),
    (Some(BUFFER_SIZE), Rule::MulDivK(BUFFER_TIME, RATE, 1_000_000), &[BUFFER_TIME, RATE]),
    (Some(PERIOD_BYTES), Rule::MulDivK(PERIOD_SIZE, FRAME_BITS, 8), &[PERIOD_SIZE, FRAME_BITS]),
    (Some(BUFFER_BYTES), Rule::MulDivK(BUFFER_SIZE, FRAME_BITS, 8), &[BUFFER_SIZE, FRAME_BITS]),
    (Some(PERIOD_TIME), Rule::MulKDiv(PERIOD_SIZE, 1_000_000, RATE), &[PERIOD_SIZE, RATE]),
    (Some(BUFFER_TIME), Rule::MulKDiv(BUFFER_SIZE, 1_000_000, RATE), &[BUFFER_SIZE, RATE]),
    (None, Rule::Subformats, &[SUBFORMAT, FORMAT]),
    (Some(BUFFER_BYTES), Rule::BufferBytesMax, &[BUFFER_BYTES]),
    // (Any rate in the range: no rule for a list of them.)
];

impl HwParams {
    fn interval(&self, param: usize) -> &Interval {
        &self.intervals[param - SAMPLE_BITS]
    }

    fn interval_mut(&mut self, param: usize) -> &mut Interval {
        &mut self.intervals[param - SAMPLE_BITS]
    }

    fn apply(&mut self, rule: Rule, var: Option<usize>) -> Result<bool, Errno> {
        let result = |p: &mut HwParams, t: Interval| p.interval_mut(var.unwrap()).refine(&t);
        match rule {
            Rule::Format => {
                let bits = *self.interval(SAMPLE_BITS);
                let mut keep = Mask::any();
                for format in 0..=FORMAT_LAST {
                    let size = physical_width(format);
                    if self.masks[FORMAT].test(format) && size > 0 && (size < bits.min || size > bits.max) {
                        keep.reset(format);
                    }
                }
                self.masks[FORMAT].refine(&keep)
            }
            Rule::SampleBits => {
                let mut t = Interval { min: u32::MAX, max: 0, flags: INTEGER };
                for format in (0..=FORMAT_LAST).filter(|&f| self.masks[FORMAT].test(f)) {
                    let size = physical_width(format);
                    if size > 0 {
                        t.min = t.min.min(size);
                        t.max = t.max.max(size);
                    }
                }
                result(self, t)
            }
            Rule::Mul(a, b) => {
                let t = interval_mul(self.interval(a), self.interval(b));
                result(self, t)
            }
            Rule::Div(a, b) => {
                let t = interval_div(self.interval(a), self.interval(b));
                result(self, t)
            }
            Rule::MulKDiv(a, k, b) => {
                let t = interval_mulkdiv(self.interval(a), k, self.interval(b));
                result(self, t)
            }
            Rule::MulDivK(a, b, k) => {
                let t = interval_muldivk(self.interval(a), self.interval(b), k);
                result(self, t)
            }
            Rule::BufferBytesMax => result(self, Interval { min: 0, max: BUFFER_BYTES_MAX, flags: INTEGER }),
            Rule::Subformats => {
                let mut allowed = Mask::none();
                allowed.set(SUBFORMAT_STD);
                if (0..=FORMAT_LAST).any(|f| self.masks[FORMAT].test(f) && linear(f)) {
                    allowed.set(SUBFORMAT_MSBITS_MAX);
                }
                self.masks[SUBFORMAT].refine(&allowed)
            }
        }
    }
}

/// What the card allows of each parameter.
fn constraints() -> ([Mask; 3], [Interval; 12]) {
    let mut masks = [Mask::any(); 3];
    masks[ACCESS] = Mask::of(1 << ACCESS_MMAP_INTERLEAVED | 1 << ACCESS_RW_INTERLEAVED);
    masks[FORMAT] = Mask::of(FORMATS);
    let mut intervals = [Interval::any(); 12];
    for param in [CHANNELS, BUFFER_SIZE, BUFFER_BYTES, SAMPLE_BITS, FRAME_BITS, PERIOD_SIZE, PERIODS] {
        intervals[param - SAMPLE_BITS].set_integer();
    }
    for (param, min, max) in [
        (CHANNELS, CHANNELS_MIN, CHANNELS_MAX),
        (RATE, RATE_MIN, RATE_MAX),
        (PERIOD_BYTES, PERIOD_BYTES_MIN, PERIOD_BYTES_MAX),
        (PERIODS, PERIODS_MIN, PERIODS_MAX),
        (BUFFER_BYTES, PERIOD_BYTES_MIN, BUFFER_BYTES_MAX),
        (BUFFER_TIME, buffer_time_min(), u32::MAX),
    ] {
        let _ = intervals[param - SAMPLE_BITS].refine(&Interval::min_max(min, max));
    }
    (masks, intervals)
}

/// Narrows the parameters the program asks about (`rmask`) to what the
/// card allows, then applies the rules until nothing changes, noting what
/// changed (`cmask`). (`snd_pcm_hw_refine`.)
fn refine(p: &mut HwParams) -> Result<(), Errno> {
    p.info = 0;
    p.fifo_size = 0;
    if p.rmask & 1 << SAMPLE_BITS != 0 {
        p.msbits = 0;
    }
    if p.rmask & 1 << RATE != 0 {
        p.rate_num = 0;
        p.rate_den = 0;
    }
    let (masks, intervals) = constraints();
    for k in ACCESS..=SUBFORMAT {
        if p.masks[k].is_empty() {
            return Err(EINVAL);
        }
        if p.rmask & 1 << k != 0 && p.masks[k].refine(&masks[k])? {
            p.cmask |= 1 << k;
        }
    }
    for k in SAMPLE_BITS..=TICK_TIME {
        if p.interval(k).is_empty() {
            return Err(EINVAL);
        }
        if p.rmask & 1 << k != 0 && p.interval_mut(k).refine(&intervals[k - SAMPLE_BITS])? {
            p.cmask |= 1 << k;
        }
    }
    // Each rule is applied again once what it's worked out from has
    // changed since it last was; at first, what was asked about has.
    let mut changed_at = [0u32; TICK_TIME + 1];
    for (k, stamp) in changed_at.iter_mut().enumerate() {
        *stamp = (p.rmask >> k & 1) as u32;
    }
    let mut applied_at = [0u32; RULES.len()];
    let mut stamp = 2;
    loop {
        let mut again = false;
        for (k, &(var, rule, from)) in RULES.iter().enumerate() {
            if !from.iter().any(|&d| changed_at[d] > applied_at[k]) {
                continue;
            }
            if p.apply(rule, var)?
                && let Some(var) = var
            {
                p.cmask |= 1 << var;
                changed_at[var] = stamp;
                again = true;
            }
            applied_at[k] = stamp;
            stamp += 1;
        }
        if !again {
            break;
        }
    }
    p.rmask = 0;
    Ok(())
}

/// Fills in what the parameters imply that wasn't asked about.
/// (`fixup_unreferenced_params`.)
fn fixup(p: &mut HwParams) -> Result<(), Errno> {
    if p.msbits == 0 {
        if p.interval(SAMPLE_BITS).single() {
            p.msbits = p.interval(SAMPLE_BITS).value();
        }
        if p.masks[FORMAT].single() {
            p.msbits = width(p.masks[FORMAT].min());
        }
    }
    if p.msbits != 0 && p.masks[FORMAT].single() {
        let format = p.masks[FORMAT].min();
        if linear(format) && width(format) != p.msbits {
            p.masks[SUBFORMAT].reset(SUBFORMAT_MSBITS_MAX);
            if p.masks[SUBFORMAT].is_empty() {
                return Err(EINVAL);
            }
        }
    }
    if p.rate_den == 0 && p.interval(RATE).single() {
        p.rate_num = p.interval(RATE).value();
        p.rate_den = 1;
    }
    if p.info == 0 {
        p.info = INFO;
    }
    Ok(())
}

/// Picks one of what's left of each (`snd_pcm_hw_params_choose`): the
/// first access, format, subformat, fewest channels, lowest rate, shortest
/// period, then the biggest buffer.
fn choose(p: &mut HwParams) -> Result<(), Errno> {
    for param in [ACCESS, FORMAT, SUBFORMAT, CHANNELS, RATE, PERIOD_TIME, BUFFER_SIZE, TICK_TIME] {
        let last = param == BUFFER_SIZE;
        let changed = match param {
            ACCESS..=SUBFORMAT if last => p.masks[param].refine_last(),
            ACCESS..=SUBFORMAT => p.masks[param].refine_first(),
            _ if last => p.interval_mut(param).refine_last()?,
            _ => p.interval_mut(param).refine_first()?,
        };
        if changed {
            p.cmask |= 1 << param;
            p.rmask |= 1 << param;
        }
        if p.rmask != 0 {
            refine(p)?;
        }
    }
    Ok(())
}

// Streams.

/// Owners of queues in Genesis's mixer, one per stream's run (Genesis's
/// own programs' are their threads' numbers, below this).
static NEXT_OWNER: AtomicUsize = AtomicUsize::new(1 << 20);

fn new_owner() -> usize {
    NEXT_OWNER.fetch_add(1, Relaxed)
}

/// The monotonic clock as Linux's `timespec`.
fn now() -> [i64; 2] {
    let ms = interrupts::ticks() * 1000 / interrupts::TIMER_HZ;
    [(ms / 1000) as i64, (ms % 1000 * 1_000_000) as i64]
}

/// Linear interpolation from a stream's rate to the mixer's.
struct Resampler {
    /// Input frames per output frame, in 32.32 fixed point.
    step: u64,
    /// Where the next output frame is, in input frames from `last` (the
    /// last frame of what came before).
    position: u64,
    last: (i32, i32),
}

impl Resampler {
    fn new(rate: u32) -> Resampler {
        Resampler { step: ((rate as u64) << 32) / audio::RATE as u64, position: 1 << 32, last: (0, 0) }
    }

    /// Adds the output for `input` frames to `out` (left, right).
    fn run(&mut self, input: &[(i32, i32)], out: &mut Vec<i16>) {
        let n = input.len() as u64;
        if n == 0 {
            return;
        }
        loop {
            let (i, fraction) = (self.position >> 32, (self.position & 0xFFFF_FFFF) as i64);
            if i > n || (i == n && fraction != 0) {
                break;
            }
            let a = if i == 0 { self.last } else { input[i as usize - 1] };
            let (l, r) = if fraction == 0 {
                a
            } else {
                let b = input[i as usize];
                (a.0 + (((b.0 - a.0) as i64 * fraction) >> 32) as i32, a.1 + (((b.1 - a.1) as i64 * fraction) >> 32) as i32)
            };
            out.push(l.clamp(-32768, 32767) as i16);
            out.push(r.clamp(-32768, 32767) as i16);
            self.position += self.step;
        }
        self.last = input[n as usize - 1];
        self.position -= n << 32;
    }
}

/// An IEEE single-precision sample (-1.0 to 1.0) as a 16-bit one, worked
/// out from its bits (the kernel has no floating point).
fn float_sample(bits: u32) -> i32 {
    let negative = bits >> 31 != 0;
    let exponent = ((bits >> 23) & 0xFF) as i32 - 127;
    let value = if exponent >= 0 {
        32768
    } else if exponent < -24 {
        0
    } else {
        let mantissa = (bits & 0x7F_FFFF) | 0x80_0000;
        // mantissa × 2^(exponent - 23) × 32768, rounded.
        let shift = (8 - exponent) as u32;
        ((mantissa as u64 + (1 << (shift - 1))) >> shift) as i32
    };
    if negative { -value.min(32768) } else { value.min(32767) }
}

/// A sample of `format` (at the start of `bytes`) as a 16-bit one.
fn sample(format: u32, bytes: &[u8]) -> i32 {
    match format {
        FORMAT_S16_LE => i16::from_le_bytes([bytes[0], bytes[1]]) as i32,
        FORMAT_S24_LE => (i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) << 8) >> 16,
        FORMAT_S24_3LE => (i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]])) >> 16,
        FORMAT_S32_LE => i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) >> 16,
        FORMAT_FLOAT_LE => float_sample(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        _ => 0,
    }
}

/// A stream's sound being played.
struct Stream {
    state: u32,
    // Set with HW_PARAMS.
    access: u32,
    format: u32,
    channels: u32,
    rate: u32,
    period_size: u64,
    buffer_size: u64,
    boundary: u64,
    // Set with SW_PARAMS.
    tstamp_mode: i32,
    avail_min: u64,
    start_threshold: u64,
    stop_threshold: u64,
    /// The program's buffer, for programs that map it to write into.
    buffer: Option<Arc<SharedMemory>>,
    /// The pointers (Linux's hw_ptr and appl_ptr, from 0 to `boundary`)
    /// as they were when this run (since PREPARE) began, and frames
    /// written since then, and heard.
    base: u64,
    written: u64,
    played: u64,
    /// Mixer frames made from what was written (resampled), and those not
    /// given to the mixer yet (before it starts).
    made: u64,
    held: Vec<i16>,
    resampler: Resampler,
    /// The mixer's queue this run plays in.
    owner: usize,
    trigger: [i64; 2],
    avail_max: u64,
}

impl Stream {
    fn frame_bytes(&self) -> usize {
        (physical_width(self.format) / 8 * self.channels) as usize
    }

    fn appl_ptr(&self) -> u64 {
        (self.base + self.written) % self.boundary.max(1)
    }

    fn hw_ptr(&self) -> u64 {
        (self.base + self.played) % self.boundary.max(1)
    }

    /// Frames written but not yet heard.
    fn hw_avail(&self) -> u64 {
        self.written - self.played
    }

    /// Room for more, in frames.
    fn avail(&self) -> u64 {
        self.buffer_size.saturating_sub(self.hw_avail())
    }

    fn running(&self) -> bool {
        matches!(self.state, RUNNING | DRAINING)
    }

    /// Works out how far the card has played, from what the mixer hasn't;
    /// a stream played out stops: drained, or run dry (XRUN), as Linux's
    /// does (`snd_pcm_update_hw_ptr`).
    fn update(&mut self) {
        if !self.running() {
            return;
        }
        let unheard = (audio::pending(self.owner) / 2) as u64;
        let heard = self.made.saturating_sub(unheard);
        let played = if unheard == 0 {
            self.written
        } else if self.made == 0 {
            0
        } else {
            (self.written as u128 * heard as u128 / self.made as u128) as u64
        };
        self.played = self.played.max(played).min(self.written);
        let avail = self.avail();
        self.avail_max = self.avail_max.max(avail);
        if self.state == DRAINING {
            if avail >= self.buffer_size {
                self.stop(SETUP);
            }
        } else if avail >= self.stop_threshold {
            self.stop(XRUN);
        }
    }

    /// Stops playing (what's still queued is dropped), into `state`.
    fn stop(&mut self, state: u32) {
        audio::flush(self.owner);
        self.owner = new_owner();
        self.held.clear();
        self.state = state;
        self.trigger = now();
    }

    /// Starts playing what's been written (`snd_pcm_start`).
    fn start(&mut self, into: u32) -> Result<(), Errno> {
        if self.state != PREPARED {
            return Err(EBADFD);
        }
        if self.hw_avail() == 0 && self.stop_threshold < self.boundary {
            return Err(EPIPE);
        }
        audio::queue(self.owner, &self.held);
        self.held = Vec::new();
        self.state = into;
        self.trigger = now();
        Ok(())
    }

    /// Ready to play from scratch: what's written from now on plays from
    /// where the card is (`snd_pcm_prepare`).
    fn prepare(&mut self) -> Result<(), Errno> {
        match self.state {
            OPEN => return Err(EBADFD),
            RUNNING | DRAINING => return Err(EBUSY),
            _ => {}
        }
        self.restart(PREPARED);
        Ok(())
    }

    /// Starts a new run from where the card is, in `state`.
    fn restart(&mut self, state: u32) {
        self.base = self.hw_ptr();
        self.written = 0;
        self.played = 0;
        self.made = 0;
        self.resampler = Resampler::new(self.rate);
        self.stop(state);
    }

    /// Takes `frames` frames from `data`, in the stream's format, for the
    /// mixer (`frames` fits in `avail`).
    fn take(&mut self, data: &[u8], frames: u64) {
        let size = self.frame_bytes();
        let bytes = physical_width(self.format) as usize / 8;
        let mut input = Vec::with_capacity(frames.min(4096) as usize);
        let mut out = Vec::new();
        for chunk in data[..frames as usize * size].chunks(4096 * size) {
            input.clear();
            for frame in chunk.chunks_exact(size) {
                let left = sample(self.format, frame);
                let right = if self.channels > 1 { sample(self.format, &frame[bytes..]) } else { left };
                input.push((left, right));
            }
            self.resampler.run(&input, &mut out);
        }
        self.written += frames;
        self.made += (out.len() / 2) as u64;
        if self.state == PREPARED {
            self.held.extend_from_slice(&out);
            if self.hw_avail() >= self.start_threshold {
                let _ = self.start(RUNNING);
            }
        } else {
            audio::queue(self.owner, &out);
        }
    }

    /// Frames silence, written (`snd_pcm_forward`, and a program writing
    /// no data).
    fn take_silence(&mut self, frames: u64) {
        let zeros = alloc::vec![0u8; frames as usize * self.frame_bytes()];
        self.take(&zeros, frames);
    }

    /// Takes back up to `frames` of what's written but not heard; how many
    /// it could (only what's not mixed yet: the card's ring isn't).
    fn rewind(&mut self, frames: u64) -> u64 {
        let wanted = frames.min(self.hw_avail());
        if wanted == 0 || self.written == 0 {
            return 0;
        }
        let out_wanted = (wanted as u128 * self.made as u128).div_ceil(self.written as u128) as usize;
        let taken = if self.state == PREPARED {
            let count = (out_wanted * 2).min(self.held.len());
            self.held.truncate(self.held.len() - count);
            count / 2
        } else {
            audio::take_back(self.owner, out_wanted * 2) / 2
        };
        let rewound = ((taken as u128 * self.written as u128 / self.made.max(1) as u128) as u64).min(wanted);
        self.written -= rewound;
        self.made -= taken as u64;
        self.played = self.played.min(self.written);
        rewound
    }

    /// Linux's checks for a stream to be written to.
    fn writable(&self) -> Result<(), Errno> {
        match self.state {
            PREPARED | RUNNING => Ok(()),
            XRUN => Err(EPIPE),
            _ => Err(EBADFD),
        }
    }

    /// How long until `frames` more frames are free, in milliseconds (at
    /// most 10: the guest's clock can run slow next to the card's).
    fn wait_ms(&self, frames: u64) -> u64 {
        if self.state != RUNNING && self.state != DRAINING {
            return 50;
        }
        let short = frames.saturating_sub(self.avail()).max(1);
        (short * 1000 / self.rate.max(1) as u64).clamp(1, 10)
    }

    /// (`snd_pcm_hwsync`)
    fn hwsync(&mut self) -> Result<(), Errno> {
        match self.state {
            RUNNING | DRAINING => {
                self.update();
                if self.state == XRUN { Err(EPIPE) } else { Ok(()) }
            }
            PREPARED => Ok(()),
            XRUN => Err(EPIPE),
            _ => Err(EBADFD),
        }
    }

    /// The program moved its pointer (writing into its mapped buffer, or
    /// taking back what it wrote).
    fn move_appl(&mut self, appl: u64) -> Result<(), Errno> {
        if appl >= self.boundary {
            return Err(EINVAL);
        }
        let old = self.appl_ptr();
        let forward = (appl + self.boundary - old) % self.boundary;
        if forward == 0 {
            return Ok(());
        }
        if forward <= self.buffer_size {
            let frames = forward.min(self.avail());
            let Some(buffer) = self.buffer.clone() else { return Err(EINVAL) };
            let size = self.frame_bytes() as u64;
            let start = old % self.buffer_size;
            let mut data = alloc::vec![0u8; (frames * size) as usize];
            let first = frames.min(self.buffer_size - start);
            buffer.read_at(start * size, &mut data[..(first * size) as usize]);
            buffer.read_at(0, &mut data[(first * size) as usize..]);
            self.take(&data, frames);
        } else if self.boundary - forward <= self.hw_avail() {
            self.rewind(self.boundary - forward);
        } else {
            return Err(EINVAL);
        }
        Ok(())
    }
}

/// A stream opened on /dev/snd/pcmC0D0p: each open is its own, all played
/// together.
pub struct Pcm {
    stream: Mutex<Stream>,
}

impl Drop for Pcm {
    fn drop(&mut self) {
        audio::flush(self.stream.lock().owner);
    }
}

impl Pcm {
    fn new() -> Arc<Pcm> {
        Arc::new(Pcm {
            stream: Mutex::new(Stream {
                state: OPEN,
                access: 0,
                format: FORMAT_S16_LE,
                channels: 2,
                rate: audio::RATE as u32,
                period_size: 0,
                buffer_size: 0,
                boundary: 1,
                tstamp_mode: 0,
                avail_min: 1,
                start_threshold: 1,
                stop_threshold: 0,
                buffer: None,
                base: 0,
                written: 0,
                played: 0,
                made: 0,
                held: Vec::new(),
                resampler: Resampler::new(audio::RATE as u32),
                owner: new_owner(),
                trigger: [0, 0],
                avail_max: 0,
            }),
        })
    }

    /// Ready to write (poll's POLLOUT), and whether it's stopped
    /// (POLLERR): as `snd_pcm_poll` has it.
    pub fn readiness(&self) -> (bool, bool, bool) {
        let mut stream = self.stream.lock();
        stream.update();
        match stream.state {
            RUNNING | PREPARED => (false, stream.avail() >= stream.avail_min, false),
            DRAINING => (false, false, false),
            _ => (false, true, true),
        }
    }

    /// Notes when to look again, for a thread waiting on it.
    pub fn watch(&self, waiting: &mut Waiting) {
        let stream = self.stream.lock();
        if stream.running() {
            let at = interrupts::ticks() + stream.wait_ms(stream.avail_min) * interrupts::TIMER_HZ / 1000;
            waiting.wake_at = Some(waiting.wake_at.map_or(at, |was| was.min(at)));
        }
    }

    /// The buffer to map at `offset` (only the data: the status and
    /// control pages aren't, and alsa-lib asks with SYNC_PTR instead).
    pub fn mapping(&self, offset: u64, len: u64) -> Result<Arc<SharedMemory>, Errno> {
        if MMAP_STATUS_AND_CONTROL.contains(&offset) {
            return Err(ENXIO);
        }
        let stream = self.stream.lock();
        let buffer = stream.buffer.clone().ok_or(EINVAL)?;
        if offset != 0 || len > buffer.size().next_multiple_of(4096) {
            return Err(EINVAL);
        }
        Ok(buffer)
    }

    /// `write`: frames, as WRITEI_FRAMES takes them.
    pub fn write(&self, data: &[u8], nonblocking: bool, slot: usize) -> Result<u64, Errno> {
        let size = {
            let stream = self.stream.lock();
            if stream.state == OPEN {
                return Err(EBADFD);
            }
            stream.frame_bytes() as u64
        };
        let frames = data.len() as u64 / size;
        self.write_frames(data.as_ptr() as u64, frames, nonblocking, slot).map(|n| n * size)
    }

    /// Writes `frames` frames from the program's memory at `address`,
    /// waiting for room unless `nonblocking`: how many it did
    /// (`snd_pcm_lib_write`).
    fn write_frames(&self, address: u64, frames: u64, nonblocking: bool, slot: usize) -> Result<u64, Errno> {
        let mut done = 0;
        if frames == 0 {
            return Ok(0);
        }
        loop {
            let wait = {
                let mut stream = self.stream.lock();
                if stream.access != ACCESS_RW_INTERLEAVED && stream.channels > 1 {
                    return Err(EINVAL);
                }
                stream.update();
                if let Err(code) = stream.writable() {
                    return if done > 0 { Ok(done) } else { Err(code) };
                }
                let avail = stream.avail();
                if avail > 0 {
                    let mut count = (frames - done).min(avail);
                    let size = stream.frame_bytes() as u64;
                    if address == 0 {
                        stream.take_silence(count);
                    } else {
                        // Copied without the stream held (the copy may
                        // wait for a page of the program's to be filled);
                        // then taken as far as there's still room.
                        drop(stream);
                        let data = match usercopy::vec(address + done * size, count * size) {
                            Ok(data) => data,
                            Err(_) => return if done > 0 { Ok(done) } else { Err(EFAULT) },
                        };
                        let mut stream = self.stream.lock();
                        stream.update();
                        if let Err(code) = stream.writable() {
                            return if done > 0 { Ok(done) } else { Err(code) };
                        }
                        if stream.frame_bytes() as u64 != size {
                            continue;
                        }
                        count = count.min(stream.avail());
                        stream.take(&data[..(count * size) as usize], count);
                    }
                    done += count;
                    if done == frames {
                        return Ok(done);
                    }
                    continue;
                }
                if nonblocking {
                    return if done > 0 { Ok(done) } else { Err(EAGAIN) };
                }
                stream.wait_ms((frames - done).min(stream.avail_min.max(1)))
            };
            if signals::interrupted(slot) {
                return if done > 0 { Ok(done) } else { Err(ERESTART) };
            }
            if scheduler::should_stop() {
                return if done > 0 { Ok(done) } else { Err(EINTR) };
            }
            scheduler::block_for(Some(interrupts::ticks() + wait * interrupts::TIMER_HZ / 1000));
        }
    }

    /// DRAIN: plays out what's written, waiting for it unless
    /// `nonblocking` (then EAGAIN: the program waits with poll).
    fn drain(&self, nonblocking: bool, slot: usize) -> Result<u64, Errno> {
        {
            let mut stream = self.stream.lock();
            stream.update();
            match stream.state {
                OPEN => return Err(EBADFD),
                PREPARED if stream.hw_avail() > 0 => stream.start(DRAINING)?,
                PREPARED | XRUN => stream.state = SETUP,
                RUNNING => stream.state = DRAINING,
                _ => {}
            }
        }
        if nonblocking {
            return Err(EAGAIN);
        }
        loop {
            let wait = {
                let mut stream = self.stream.lock();
                stream.update();
                if stream.state != DRAINING {
                    return Ok(0);
                }
                stream.wait_ms(stream.buffer_size)
            };
            if signals::interrupted(slot) {
                return Err(ERESTART);
            }
            if scheduler::should_stop() {
                return Err(EINTR);
            }
            scheduler::block_for(Some(interrupts::ticks() + wait * interrupts::TIMER_HZ / 1000));
        }
    }

    fn status(&self, address: u64, extended: bool) -> Result<u64, Errno> {
        let mut status: Status = zeroed();
        if extended {
            status.audio_tstamp_data = get(address + 92)?;
        }
        let mut stream = self.stream.lock();
        status.state = stream.state;
        if stream.state != OPEN {
            stream.update();
            status.state = stream.state;
            status.trigger_tstamp = stream.trigger;
            if stream.tstamp_mode != 0 {
                status.tstamp = now();
            }
            status.appl_ptr = stream.appl_ptr();
            status.hw_ptr = stream.hw_ptr();
            status.avail = stream.avail();
            status.delay = if stream.running() { stream.hw_avail() as i64 } else { 0 };
            status.avail_max = stream.avail_max.max(status.avail);
            stream.avail_max = 0;
            let played = stream.played * 1_000_000_000 / stream.rate.max(1) as u64;
            status.audio_tstamp = [(played / 1_000_000_000) as i64, (played % 1_000_000_000) as i64];
        }
        drop(stream);
        put(address, &status).map(|()| 0)
    }

    fn sync_ptr(&self, address: u64) -> Result<u64, Errno> {
        let mut sync: SyncPtr = get(address)?;
        let mut stream = self.stream.lock();
        if sync.flags & SYNC_PTR_HWSYNC != 0 {
            stream.hwsync()?;
        }
        if sync.flags & SYNC_PTR_APPL == 0 {
            stream.move_appl(sync.appl_ptr)?;
        }
        if sync.flags & SYNC_PTR_AVAIL_MIN == 0 {
            stream.avail_min = sync.avail_min.max(1);
        }
        if stream.running() {
            stream.update();
        }
        sync.appl_ptr = stream.appl_ptr();
        sync.avail_min = stream.avail_min;
        sync.state = stream.state;
        sync.hw_ptr = stream.hw_ptr();
        sync.tstamp = now();
        sync.suspended_state = 0;
        let played = stream.played * 1_000_000_000 / stream.rate.max(1) as u64;
        sync.audio_tstamp = [(played / 1_000_000_000) as i64, (played % 1_000_000_000) as i64];
        drop(stream);
        put(address, &sync).map(|()| 0)
    }

    fn hw_params(&self, address: u64, set: bool) -> Result<u64, Errno> {
        let mut p: HwParams = get(address)?;
        if !set {
            refine(&mut p)?;
            fixup(&mut p)?;
            return put(address, &p).map(|()| 0);
        }
        let mut stream = self.stream.lock();
        if !matches!(stream.state, OPEN | SETUP | PREPARED) {
            return Err(EBADFD);
        }
        p.rmask = !0;
        let chosen = refine(&mut p).and_then(|()| choose(&mut p)).and_then(|()| fixup(&mut p));
        if let Err(code) = chosen {
            stream.stop(OPEN);
            stream.buffer = None;
            return Err(code);
        }
        stream.access = p.masks[ACCESS].min();
        stream.format = p.masks[FORMAT].min();
        stream.channels = p.interval(CHANNELS).min;
        stream.rate = p.interval(RATE).min;
        stream.period_size = p.interval(PERIOD_SIZE).min as u64;
        stream.buffer_size = p.interval(BUFFER_SIZE).min as u64;
        if stream.buffer_size == 0 || stream.channels == 0 || stream.frame_bytes() == 0 {
            stream.state = OPEN;
            return Err(EINVAL);
        }
        // The defaults for the software parameters.
        stream.tstamp_mode = 0;
        stream.avail_min = stream.period_size.max(1);
        stream.start_threshold = 1;
        stream.stop_threshold = stream.buffer_size;
        stream.boundary = stream.buffer_size;
        while stream.boundary * 2 <= i64::MAX as u64 - stream.buffer_size {
            stream.boundary *= 2;
        }
        let memory = SharedMemory::new(false);
        memory.resize(stream.buffer_size * stream.frame_bytes() as u64).map_err(|_| ENOMEM)?;
        stream.buffer = Some(memory);
        stream.restart(SETUP);
        stream.base = 0;
        drop(stream);
        put(address, &p).map(|()| 0)
    }

    fn sw_params(&self, address: u64) -> Result<u64, Errno> {
        let mut p: SwParams = get(address)?;
        let mut stream = self.stream.lock();
        if stream.state == OPEN {
            return Err(EBADFD);
        }
        if !(0..=1).contains(&p.tstamp_mode) || (p.proto >= 0x0002_000C && p.tstamp_type > 2) || p.avail_min == 0 {
            return Err(EINVAL);
        }
        if p.silence_size >= stream.boundary {
            if p.silence_threshold != 0 {
                return Err(EINVAL);
            }
        } else if p.silence_size > p.silence_threshold || p.silence_threshold > stream.buffer_size {
            return Err(EINVAL);
        }
        stream.tstamp_mode = p.tstamp_mode;
        stream.avail_min = p.avail_min;
        stream.start_threshold = p.start_threshold;
        stream.stop_threshold = p.stop_threshold;
        p.boundary = stream.boundary;
        stream.update();
        drop(stream);
        put(address, &p).map(|()| 0)
    }

    pub fn ioctl(&self, request: u64, argument: u64, nonblocking: bool, slot: usize) -> Result<u64, Errno> {
        match request {
            PCM_PVERSION => put(argument, &PCM_VERSION).map(|()| 0),
            PCM_INFO => put(argument, &pcm_info()).map(|()| 0),
            PCM_TSTAMP | PCM_USER_PVERSION => get::<u32>(argument).map(|_| 0),
            PCM_TTSTAMP => match get::<i32>(argument)? {
                0..=2 => Ok(0),
                _ => Err(EINVAL),
            },
            PCM_HW_REFINE => self.hw_params(argument, false),
            PCM_HW_PARAMS => self.hw_params(argument, true),
            PCM_HW_FREE => {
                let mut stream = self.stream.lock();
                if !matches!(stream.state, OPEN | SETUP | PREPARED) {
                    return Err(EBADFD);
                }
                stream.stop(OPEN);
                stream.buffer = None;
                Ok(0)
            }
            PCM_SW_PARAMS => self.sw_params(argument),
            PCM_STATUS => self.status(argument, false),
            PCM_STATUS_EXT => self.status(argument, true),
            PCM_DELAY => {
                let mut stream = self.stream.lock();
                stream.hwsync()?;
                let delay = stream.hw_avail() as i64;
                drop(stream);
                put(argument, &delay).map(|()| 0)
            }
            PCM_HWSYNC => self.stream.lock().hwsync().map(|()| 0),
            PCM_SYNC_PTR => self.sync_ptr(argument),
            PCM_CHANNEL_INFO => {
                let mut info: ChannelInfo = get(argument)?;
                let stream = self.stream.lock();
                if stream.state == OPEN {
                    return Err(EBADFD);
                }
                if info.channel >= stream.channels {
                    return Err(EINVAL);
                }
                let size = physical_width(stream.format);
                info.offset = 0;
                info.first = info.channel * size;
                info.step = stream.channels * size;
                drop(stream);
                put(argument, &info).map(|()| 0)
            }
            PCM_PREPARE => self.stream.lock().prepare().map(|()| 0),
            PCM_RESET => {
                let mut stream = self.stream.lock();
                match stream.state {
                    RUNNING | PREPARED => {
                        stream.update();
                        // What's not heard is dropped: the pointers meet.
                        let state = stream.state;
                        stream.restart(state);
                        Ok(0)
                    }
                    _ => Err(EBADFD),
                }
            }
            PCM_START => self.stream.lock().start(RUNNING).map(|()| 0),
            PCM_DROP => {
                let mut stream = self.stream.lock();
                if stream.state == OPEN {
                    return Err(EBADFD);
                }
                stream.update();
                stream.stop(SETUP);
                Ok(0)
            }
            PCM_DRAIN => self.drain(nonblocking, slot),
            PCM_PAUSE | PCM_RESUME => Err(ENOSYS),
            PCM_REWIND | PCM_FORWARD => {
                let frames: u64 = get(argument)?;
                put(argument, &0u64)?;
                let mut stream = self.stream.lock();
                match stream.state {
                    PREPARED | RUNNING => {}
                    XRUN => return Err(EPIPE),
                    _ => return Err(EBADFD),
                }
                stream.update();
                let moved = if request == PCM_REWIND {
                    stream.rewind(frames)
                } else {
                    let count = frames.min(stream.avail());
                    stream.take_silence(count);
                    count
                };
                drop(stream);
                put(argument, &moved).map(|()| 0)
            }
            PCM_XRUN => {
                let mut stream = self.stream.lock();
                match stream.state {
                    XRUN => Ok(0),
                    RUNNING | DRAINING => {
                        stream.stop(XRUN);
                        Ok(0)
                    }
                    _ => Err(EBADFD),
                }
            }
            PCM_WRITEI_FRAMES => {
                let mut transfer: Xferi = get(argument)?;
                if self.stream.lock().state == OPEN {
                    return Err(EBADFD);
                }
                let result = self.write_frames(transfer.buf, transfer.frames, nonblocking, slot);
                transfer.result = match result {
                    Ok(frames) => frames as i64,
                    Err(code) => -(code as i64),
                };
                put(argument, &transfer)?;
                result.map(|_| 0)
            }
            // A playback stream isn't read.
            PCM_READI_FRAMES => Err(EBADFD),
            _ => Err(ENOTTY),
        }
    }
}

fn pcm_info() -> PcmInfo {
    let mut info: PcmInfo = zeroed();
    fill(&mut info.id, CARD_ID);
    fill(&mut info.name, PCM_NAME);
    fill(&mut info.subname, b"subdevice #0");
    info.subdevices_count = 1;
    info.subdevices_avail = 1;
    info
}

/// The card's control device: what card it is, and what streams it has.
pub fn control_ioctl(request: u64, argument: u64) -> Result<u64, Errno> {
    match request {
        CTL_PVERSION => put(argument, &CTL_VERSION).map(|()| 0),
        CTL_CARD_INFO => {
            let mut info: CardInfo = zeroed();
            fill(&mut info.id, CARD_ID);
            fill(&mut info.driver, CARD_DRIVER);
            fill(&mut info.name, CARD_NAME);
            let longname = alloc::format!("Genesis sound, on {}", audio::description().unwrap_or("no card"));
            fill(&mut info.longname, longname.as_bytes());
            fill(&mut info.mixername, CARD_NAME);
            put(argument, &info).map(|()| 0)
        }
        // No controls (volume is Genesis's own).
        CTL_ELEM_LIST => {
            let mut list: ElemList = get(argument)?;
            list.used = 0;
            list.count = 0;
            put(argument, &list).map(|()| 0)
        }
        CTL_SUBSCRIBE_EVENTS => {
            let asked: i32 = get(argument)?;
            if asked < 0 { put(argument, &0i32).map(|()| 0) } else { Ok(0) }
        }
        // One stream: device 0 (-1 asks for the first, 0 for the next).
        CTL_PCM_NEXT_DEVICE => {
            let after: i32 = get(argument)?;
            put(argument, &if after < 0 { 0i32 } else { -1 }).map(|()| 0)
        }
        CTL_PCM_INFO => {
            let asked: PcmInfo = get(argument)?;
            if asked.device != 0 {
                return Err(ENXIO);
            }
            if asked.stream != 0 {
                return Err(ENOENT);
            }
            if asked.subdevice != 0 && asked.subdevice != u32::MAX {
                return Err(ENXIO);
            }
            put(argument, &pcm_info()).map(|()| 0)
        }
        CTL_PCM_PREFER_SUBDEVICE => get::<i32>(argument).map(|_| 0),
        CTL_HWDEP_NEXT_DEVICE | CTL_RAWMIDI_NEXT_DEVICE | CTL_UMP_NEXT_DEVICE => put(argument, &-1i32).map(|()| 0),
        CTL_POWER_STATE => put(argument, &0u32).map(|()| 0),
        _ => Err(ENOTTY),
    }
}

/// Opens one of the device files.
pub fn open(path: &str) -> Result<crate::files::OpenFile, Errno> {
    if !present() {
        return Err(ENOENT);
    }
    match path {
        CONTROL => Ok(crate::files::OpenFile::SoundControl),
        PLAYBACK => Ok(crate::files::OpenFile::SoundPcm(Pcm::new())),
        _ => Err(ENOENT),
    }
}
