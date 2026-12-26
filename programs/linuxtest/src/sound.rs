//! Sound, as alsa-lib plays it: the card's control device (what card, what
//! streams), then a stream on /dev/snd/pcmC0D0p: its version and name,
//! the status page not mapped (alsa-lib then uses SYNC_PTR), parameters
//! narrowed by Linux's rules (HW_REFINE) and fixed (HW_PARAMS), software
//! parameters, PREPARE, frames written (WRITEI_FRAMES), taken back and
//! skipped (REWIND, FORWARD), START, poll, DRAIN; a stream run dry (XRUN,
//! then EPIPE until PREPARE); and one written through its mapped buffer.
//! Only silence is played. Buffers are 32768 frames (683 ms at 48 kHz):
//! the shortest Genesis allows follows how far its mixer writes ahead of
//! the card, up to 660 ms in a busy QEMU.

use super::*;

const O_RDONLY: u64 = 0;
const O_RDWR: u64 = 2;
const O_NONBLOCK: u64 = 0o4000;
const O_CLOEXEC: u64 = 0o2000000;
const ENOENT: i64 = 2;
const ENXIO: i64 = 6;
const EAGAIN: i64 = 11;
const EINVAL: i64 = 22;
const EPIPE: i64 = 32;

const CTL_PVERSION: u64 = 0x8004_5500;
const CTL_CARD_INFO: u64 = 0x8178_5501;
const CTL_PCM_NEXT_DEVICE: u64 = 0x8004_5530;
const CTL_PCM_INFO: u64 = 0xC120_5531;

const PCM_PVERSION: u64 = 0x8004_4100;
const PCM_INFO: u64 = 0x8120_4101;
const PCM_TTSTAMP: u64 = 0x4004_4103;
const PCM_USER_PVERSION: u64 = 0x4004_4104;
const PCM_HW_REFINE: u64 = 0xC260_4110;
const PCM_HW_PARAMS: u64 = 0xC260_4111;
const PCM_SW_PARAMS: u64 = 0xC088_4113;
const PCM_STATUS: u64 = 0x8098_4120;
const PCM_DELAY: u64 = 0x8008_4121;
const PCM_SYNC_PTR: u64 = 0xC088_4123;
const PCM_CHANNEL_INFO: u64 = 0x8018_4132;
const PCM_PREPARE: u64 = 0x4140;
const PCM_START: u64 = 0x4142;
const PCM_DROP: u64 = 0x4143;
const PCM_DRAIN: u64 = 0x4144;
const PCM_REWIND: u64 = 0x4008_4146;
const PCM_FORWARD: u64 = 0x4008_4149;
const PCM_WRITEI_FRAMES: u64 = 0x4018_4150;

const SETUP: u32 = 1;
const PREPARED: u32 = 2;
const RUNNING: u32 = 3;
const XRUN: u32 = 4;

const ACCESS: usize = 0;
const FORMAT: usize = 1;
const SAMPLE_BITS: usize = 8;
const FRAME_BITS: usize = 9;
const CHANNELS: usize = 10;
const RATE: usize = 11;
const PERIOD_SIZE: usize = 13;
const PERIODS: usize = 15;
const BUFFER_TIME: usize = 16;
const BUFFER_SIZE: usize = 17;
const BUFFER_BYTES: usize = 18;

const S16_LE: u32 = 2;
const S32_LE: u32 = 10;
const MMAP_INTERLEAVED: u32 = 0;
const RW_INTERLEAVED: u32 = 3;

/// `struct snd_pcm_hw_params` (608 bytes).
#[repr(C, align(8))]
struct HwParams([u8; 608]);

impl HwParams {
    /// Anything (`snd_pcm_hw_params_any`): every mask full, every interval
    /// 0 to the most, all asked about.
    fn any() -> HwParams {
        let mut p = HwParams([0; 608]);
        for k in 0..3 {
            p.0[4 + k * 32..4 + k * 32 + 8].fill(0xFF);
        }
        for i in 0..12 {
            p.0[260 + i * 12 + 4..260 + i * 12 + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        p.set_word(512, !0);
        p
    }

    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.0[at..at + 4].try_into().unwrap())
    }

    fn set_word(&mut self, at: usize, value: u32) {
        self.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// The mask's first 32 bits.
    fn mask(&self, k: usize) -> u32 {
        self.word(4 + k * 32)
    }

    fn only(&mut self, k: usize, bit: u32) {
        self.0[4 + k * 32..4 + k * 32 + 32].fill(0);
        self.set_word(4 + k * 32, 1 << bit);
        self.set_word(512, self.word(512) | 1 << k);
    }

    fn interval(&self, param: usize) -> (u32, u32) {
        let at = 260 + (param - 8) * 12;
        (self.word(at), self.word(at + 4))
    }

    fn set(&mut self, param: usize, value: u32) {
        let at = 260 + (param - 8) * 12;
        self.set_word(at, value);
        self.set_word(at + 4, value);
        self.set_word(at + 8, 0);
        self.set_word(512, self.word(512) | 1 << param);
    }
}

fn ioctl<T>(fd: i64, request: u64, argument: &mut T) -> i64 {
    sys(IOCTL, &[fd as u64, request, argument as *mut T as u64])
}

fn text(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end]).unwrap_or("?")
}

/// The stream's state, hardware and application pointers, room, delay.
fn status(fd: i64) -> (u32, u64, u64, u64, i64) {
    let mut raw = [0u64; 19];
    ioctl(fd, PCM_STATUS, &mut raw);
    (raw[0] as u32, raw[6], raw[5], raw[8], raw[7] as i64)
}

/// SYNC_PTR as alsa-lib's fallback uses it: `flags`, and the application
/// pointer and avail_min to set (unless flags say to take the stream's).
/// Gives the state, hardware and application pointers.
fn sync_ptr(fd: i64, flags: u32, appl: u64, avail_min: u64) -> (i64, u32, u64, u64) {
    let mut raw = [0u64; 17];
    raw[0] = flags as u64;
    raw[9] = appl;
    raw[10] = avail_min;
    let result = ioctl(fd, PCM_SYNC_PTR, &mut raw);
    (result, raw[1] as u32, raw[2], raw[9])
}

/// Writes `frames` frames from `data` (WRITEI_FRAMES): the result.
fn write_frames(fd: i64, data: &[u8], frames: u64) -> i64 {
    let mut transfer = [0u64, data.as_ptr() as u64, frames];
    let code = ioctl(fd, PCM_WRITEI_FRAMES, &mut transfer);
    if code < 0 { code } else { transfer[0] as i64 }
}

/// Software parameters: avail_min, start and stop thresholds. Gives the
/// result and the boundary.
fn sw_params(fd: i64, avail_min: u64, start: u64, stop: u64) -> (i64, u64) {
    let mut raw = [0u64; 17];
    raw[0] = 1 << 32; // period_step 1
    raw[2] = avail_min;
    raw[4] = start;
    raw[5] = stop;
    raw[9] = 0x0002_0012; // proto
    let result = ioctl(fd, PCM_SW_PARAMS, &mut raw);
    (result, raw[8])
}

/// Hardware parameters: format, channels, rate, period size, periods.
fn hw_params(fd: i64, access: u32, format: u32, channels: u32, rate: u32, period: u32, periods: u32) -> (i64, HwParams) {
    let mut p = HwParams::any();
    p.only(ACCESS, access);
    p.only(FORMAT, format);
    p.set(CHANNELS, channels);
    p.set(RATE, rate);
    p.set(PERIOD_SIZE, period);
    p.set(PERIODS, periods);
    let result = ioctl(fd, PCM_HW_PARAMS, &mut p);
    (result, p)
}

pub fn run() {
    // A priority-inheriting lock, as musl tries one to see if there are
    // any (libpulse asks for them; only success or ENOTSUP will do).
    let word = 0u32;
    let pi = sys(FUTEX, &[&word as *const u32 as u64, 6, 0, 0, 0, 0]);
    check(pi == -95 && word == 0, format_args!("FUTEX_LOCK_PI says it isn't here as ENOTSUP ({pi}), as libpulse expects"));

    let control = sys(OPEN, &[c"/dev/snd/controlC0".as_ptr() as u64, O_RDONLY | O_CLOEXEC]);
    if control == -ENOENT {
        check(true, format_args!("no sound card: sound not checked"));
        return;
    }
    let mut version = 0u32;
    let versioned = ioctl(control, CTL_PVERSION, &mut version);
    let mut card = [0u8; 376];
    let described = ioctl(control, CTL_CARD_INFO, &mut card);
    let (mut first, mut next) = (-1i32, 0i32);
    ioctl(control, CTL_PCM_NEXT_DEVICE, &mut first);
    ioctl(control, CTL_PCM_NEXT_DEVICE, &mut next);
    let mut info = [0u8; 288];
    let playback = ioctl(control, CTL_PCM_INFO, &mut info);
    let name = text(&info[80..160]);
    // As musl's ioctl passes it: a C int, sign-extended (Linux uses the
    // low 32 bits).
    let mut again = [0u8; 376];
    let extended = sys(IOCTL, &[control as u64, CTL_CARD_INFO as u32 as i32 as i64 as u64, again.as_mut_ptr() as u64]);
    check(extended == 0 && again[24..31] == *b"Genesis", format_args!("an ioctl's request sign-extended, as musl passes it, is the same request ({extended})"));
    let mut capture_info = [0u8; 288];
    capture_info[8] = 1;
    let capture = ioctl(control, CTL_PCM_INFO, &mut capture_info);
    sys(CLOSE, &[control as u64]);
    check(
        control >= 0 && versioned == 0 && version >> 16 == 2 && described == 0 && first == 0 && next == -1 && playback == 0 && capture == -ENOENT,
        format_args!("ALSA's control device: card {:?}, driver {:?}; one stream to play ({name:?}), none to record ({capture})", text(&card[8..24]), text(&card[24..40])),
    );

    // Opened as alsa-lib opens it.
    let pcm = sys(OPEN, &[c"/dev/snd/pcmC0D0p".as_ptr() as u64, O_RDWR | O_NONBLOCK | O_CLOEXEC]);
    let mut version = 0u32;
    let versioned = ioctl(pcm, PCM_PVERSION, &mut version);
    let mut info = [0u8; 288];
    let named = ioctl(pcm, PCM_INFO, &mut info);
    let mut user_version = 0x0002_0012u32;
    let told = ioctl(pcm, PCM_USER_PVERSION, &mut user_version);
    let mut monotonic = 1i32;
    let stamped = ioctl(pcm, PCM_TTSTAMP, &mut monotonic);
    let status_page = sys(MMAP, &[0, 4096, 1, 1, pcm as u64, 0x8200_0000]);
    let mut record = [0u8; 144];
    sys(FSTAT, &[pcm as u64, record.as_mut_ptr() as u64]);
    let mode = u32::from_le_bytes(record[24..28].try_into().unwrap());
    let device = u64::from_le_bytes(record[40..48].try_into().unwrap());
    check(
        pcm >= 0 && versioned == 0 && version == 0x0002_0012 && named == 0 && told == 0 && stamped == 0 && status_page == -ENXIO,
        format_args!("a stream opened: version {version:#x}, {:?}; its status page isn't mapped (ENXIO: alsa-lib uses SYNC_PTR)", text(&info[80..160])),
    );
    check(mode & 0o170000 == 0o020000 && device == (116 << 8) | 16, format_args!("it's a character device, 116:16 (mode {mode:o}, device {device:#x})"));

    // What the card allows, narrowed by Linux's rules.
    let mut p = HwParams::any();
    let refined = ioctl(pcm, PCM_HW_REFINE, &mut p);
    let (channels, rate, shortest) = (p.interval(CHANNELS), p.interval(RATE), p.interval(BUFFER_TIME).0);
    check(
        refined == 0 && channels == (1, 2) && rate == (8000, 192_000) && p.mask(FORMAT) & 1 << S16_LE != 0 && p.mask(ACCESS) == 1 << MMAP_INTERLEAVED | 1 << RW_INTERLEAVED && (100_000..=660_000).contains(&shortest),
        format_args!("HW_REFINE of anything: channels {channels:?}, rates {rate:?}, formats {:#x}, access {:#x}, a buffer of {} ms at least", p.mask(FORMAT), p.mask(ACCESS), shortest / 1000),
    );
    let mut p = HwParams::any();
    p.only(FORMAT, S16_LE);
    p.set(CHANNELS, 2);
    p.set(RATE, 48_000);
    p.set(PERIOD_SIZE, 8192);
    p.set(PERIODS, 4);
    let refined = ioctl(pcm, PCM_HW_REFINE, &mut p);
    let (buffer, bytes, frame, sample) = (p.interval(BUFFER_SIZE), p.interval(BUFFER_BYTES), p.interval(FRAME_BITS), p.interval(SAMPLE_BITS));
    check(
        refined == 0 && buffer == (32768, 32768) && bytes == (131072, 131072) && frame == (32, 32) && sample == (16, 16),
        format_args!("HW_REFINE works out the rest: buffer {buffer:?} frames, {bytes:?} bytes, {frame:?} bits a frame"),
    );
    let mut p = HwParams::any();
    p.set(RATE, 44_100);
    p.set(BUFFER_TIME, 800_000);
    let refined = ioctl(pcm, PCM_HW_REFINE, &mut p);
    let buffer = p.interval(BUFFER_SIZE);
    let mut too_many = HwParams::any();
    too_many.set(CHANNELS, 3);
    let refused = ioctl(pcm, PCM_HW_REFINE, &mut too_many);
    check(refined == 0 && buffer == (35280, 35280) && refused == -EINVAL, format_args!("0.8 seconds at 44.1 kHz is {buffer:?} frames; three channels are refused ({refused})"));

    // Set up: 16 bits, stereo, 48 kHz, 4 periods of 8192 frames.
    let (set, p) = hw_params(pcm, RW_INTERLEAVED, S16_LE, 2, 48_000, 8192, 4);
    let rate = (p.word(528), p.word(532));
    let (software, boundary) = sw_params(pcm, 8192, 32768, 32768);
    let prepared = sys(IOCTL, &[pcm as u64, PCM_PREPARE]);
    let (state, _, _, avail, _) = status(pcm);
    check(
        set == 0 && p.interval(BUFFER_SIZE) == (32768, 32768) && rate == (48_000, 1) && software == 0 && boundary >= 32768 && boundary % 32768 == 0 && prepared == 0 && state == PREPARED && avail == 32768,
        format_args!("HW_PARAMS, SW_PARAMS (boundary {boundary}), PREPARE: prepared, {avail} frames free"),
    );

    // Written, taken back, skipped, before it starts.
    let silence = [0u8; 32768 * 4];
    let written = write_frames(pcm, &silence, 1024);
    let (_, _, appl, after_write, delay) = status(pcm);
    let mut frames = 512u64;
    let rewound = ioctl(pcm, PCM_REWIND, &mut frames);
    let rewound_frames = frames;
    let mut frames = 256u64;
    let forwarded = ioctl(pcm, PCM_FORWARD, &mut frames);
    let (_, _, appl_after, _, _) = status(pcm);
    check(
        written == 1024 && appl == 1024 && after_write == 31744 && delay == 0 && rewound == 0 && rewound_frames == 512 && forwarded == 0 && frames == 256 && appl_after == 768,
        format_args!("WRITEI_FRAMES {written} frames ({after_write} free); REWIND {rewound_frames}, FORWARD {frames}: the pointer at {appl_after}"),
    );

    // Started: it plays; poll says when there's room.
    let started = sys(IOCTL, &[pcm as u64, PCM_START]);
    let (synced, state, _, appl) = sync_ptr(pcm, 1 | 2 | 4, 0, 0);
    let mut poll = [pcm as u32, 4];
    let ready = sys(POLL, &[poll.as_mut_ptr() as u64, 1, 2000]);
    let more = write_frames(pcm, &silence, 32768);
    let full = write_frames(pcm, &silence, 32768);
    let begun = now_ms();
    poll[1] = 4;
    let room = sys(POLL, &[poll.as_mut_ptr() as u64, 1, 2000]);
    let waited = now_ms() - begun;
    let mut delay = 0i64;
    let delayed = ioctl(pcm, PCM_DELAY, &mut delay);
    check(
        started == 0 && synced == 0 && state == RUNNING && appl == 768 && ready == 1 && more > 0 && (full == -EAGAIN || full > 0) && room == 1 && delayed == 0 && delay > 0,
        format_args!("START: running; poll: room; {more} more frames written, then full ({full}); poll waited {waited} ms for room; {delay} frames to be heard"),
    );

    // Drained: waits (once it's made to wait) until all of it has played.
    let drained_now = sys(IOCTL, &[pcm as u64, PCM_DRAIN]);
    sys(FCNTL, &[pcm as u64, 4, 0]);
    let begun = now_ms();
    let drained = sys(IOCTL, &[pcm as u64, PCM_DRAIN]);
    let took = now_ms() - begun;
    let (state, hw, appl, avail, _) = status(pcm);
    check(
        drained_now == -EAGAIN && drained == 0 && state == SETUP && hw == appl && avail == 32768,
        format_args!("DRAIN: EAGAIN when it mustn't wait; waiting, it took {took} ms; then set up again, all heard ({hw} of {appl})"),
    );

    // Run dry: stopped (XRUN), and EPIPE until it's prepared again.
    sw_params(pcm, 8192, 1, 32768);
    sys(IOCTL, &[pcm as u64, PCM_PREPARE]);
    let written = write_frames(pcm, &silence, 256);
    let (_, started, _, _) = sync_ptr(pcm, 1 | 2 | 4, 0, 0);
    let mut state = RUNNING;
    for _ in 0..200 {
        state = status(pcm).0;
        if state != RUNNING {
            break;
        }
        nap(10);
    }
    let refused = write_frames(pcm, &silence, 256);
    let prepared = sys(IOCTL, &[pcm as u64, PCM_PREPARE]);
    check(
        written == 256 && started == RUNNING && state == XRUN && refused == -EPIPE && prepared == 0 && status(pcm).0 == PREPARED,
        format_args!("started by its threshold, it runs dry: XRUN, writes EPIPE ({refused}), PREPARE again"),
    );

    // Written through its mapped buffer: 32 bits, mono, 44.1 kHz.
    let (set, _) = hw_params(pcm, MMAP_INTERLEAVED, S32_LE, 1, 44_100, 8192, 4);
    sw_params(pcm, 8192, 65536, 32768);
    sys(IOCTL, &[pcm as u64, PCM_PREPARE]);
    let mut channel = [0u32; 6];
    let described = ioctl(pcm, PCM_CHANNEL_INFO, &mut channel);
    let buffer = sys(MMAP, &[0, 131072, 3, 1, pcm as u64, 0]);
    if buffer > 0 {
        unsafe { core::ptr::write_bytes(buffer as *mut u8, 0, 131072) };
    }
    let (moved, _, _, appl) = sync_ptr(pcm, 4, 512, 0);
    let (_, _, _, avail, _) = status(pcm);
    let started = sys(IOCTL, &[pcm as u64, PCM_START]);
    let dropped = sys(IOCTL, &[pcm as u64, PCM_DROP]);
    let state = status(pcm).0;
    if buffer > 0 {
        sys(MUNMAP, &[buffer as u64, 131072]);
    }
    check(
        set == 0 && described == 0 && channel[2..4] == [0, 0] && channel[4] == 0 && channel[5] == 32 && buffer > 0 && moved == 0 && appl == 512 && avail == 32256 && started == 0 && dropped == 0 && state == SETUP,
        format_args!("mapped: written in its buffer, the pointer moved with SYNC_PTR ({appl}; {avail} free), started, DROP: set up again"),
    );

    // Two streams at once, each its own.
    let other = sys(OPEN, &[c"/dev/snd/pcmC0D0p".as_ptr() as u64, O_RDWR | O_NONBLOCK | O_CLOEXEC]);
    let (set, _) = hw_params(other, RW_INTERLEAVED, S16_LE, 1, 22_050, 4096, 4);
    let other_prepared = sys(IOCTL, &[other as u64, PCM_PREPARE]);
    let ours = status(pcm).0;
    sys(CLOSE, &[other as u64]);
    let closed = sys(CLOSE, &[pcm as u64]);
    check(other >= 0 && set == 0 && other_prepared == 0 && ours == SETUP && closed == 0, format_args!("a second stream at once, set up apart from the first"));
}

/// `linuxtest tone RATE FORMAT CHANNELS MS`: plays a 1 kHz tone at half
/// loudness (FORMAT s16, s32 or float), written as it plays and drained,
/// for checking what the card heard (QEMU's recording).
pub fn tone(rate: u32, format: &str, channels: u32, ms: u32) {
    let (format, size) = match format {
        "s32" => (S32_LE, 4),
        "float" => (14, 4),
        _ => (S16_LE, 2),
    };
    let pcm = sys(OPEN, &[c"/dev/snd/pcmC0D0p".as_ptr() as u64, O_RDWR | O_CLOEXEC]);
    let (set, _) = hw_params(pcm, RW_INTERLEAVED, format, channels, rate, 1024, 32);
    let (software, _) = sw_params(pcm, 1024, 32768, 32768);
    let prepared = sys(IOCTL, &[pcm as u64, PCM_PREPARE]);
    // sin and cos of the step, 2π × 1000 / rate, in 2^-30 fixed point (by
    // their series), then a rotation per frame.
    const ONE: i64 = 1 << 30;
    let x = 6_746_518_852i64 * 1000 / rate as i64; // 2π × 2^30 × 1000 / rate
    let x2 = x * x >> 30;
    let sin_x = x - (x * x2 >> 30) / 6 + (x * (x2 * x2 >> 30) >> 30) / 120;
    let cos_x = ONE - x2 / 2 + (x2 * x2 >> 30) / 24 - ((x2 * x2 >> 30) * x2 >> 30) / 720;
    let (mut s, mut c) = (0i64, ONE);
    let total = rate as u64 * ms as u64 / 1000;
    let mut frames = [0u8; 1024 * 8];
    let mut done = 0;
    let mut failed = 0;
    while done < total {
        let count = (total - done).min(1024) as usize;
        for i in 0..count {
            let value = s as f32 / ONE as f32 * 0.5;
            for channel in 0..channels as usize {
                let at = (i * channels as usize + channel) * size;
                match format {
                    S16_LE => frames[at..at + 2].copy_from_slice(&((s / 2 >> 15) as i16).to_le_bytes()),
                    S32_LE => frames[at..at + 4].copy_from_slice(&((s / 2) << 1).clamp(i32::MIN as i64, i32::MAX as i64).to_le_bytes()[..4]),
                    _ => frames[at..at + 4].copy_from_slice(&value.to_le_bytes()),
                }
            }
            (s, c) = ((s * cos_x + c * sin_x) >> 30, (c * cos_x - s * sin_x) >> 30);
        }
        let written = write_frames(pcm, &frames, count as u64);
        if written <= 0 {
            failed = written;
            break;
        }
        done += written as u64;
    }
    sys(FCNTL, &[pcm as u64, 4, 0]);
    let drained = sys(IOCTL, &[pcm as u64, PCM_DRAIN]);
    sys(CLOSE, &[pcm as u64]);
    check(
        set == 0 && software == 0 && prepared == 0 && failed == 0 && drained == 0,
        format_args!("a {ms} ms tone at {rate} Hz played ({done} frames; {failed}, drained {drained})"),
    );
}
