//! Video: plays VP9 video from WebM (and IVF) files, fitted to the window,
//! with Opus sound.
//!
//! Space (or the button) plays and pauses; ← and → jump 5 seconds; Home goes
//! back to the start; clicking the bar under the picture jumps there. With
//! sound, the sound card keeps time and the picture follows it.
//!
//!   video                      the first video in the current folder
//!   video clip.webm            that file
//!   video http://host/x.webm   a file from the web (up to 8 MB for now)
//!   video --bench clip.webm    decode every frame as fast as it can (twice,
//!                              timing the second), print the speed, quit

#![no_std]
#![no_main]

extern crate alloc;

mod sound;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use genesis::gui::{ellipsize, fonts, keys};
use genesis::ui::{Rect, Style, Ui};
use genesis::{Color, Event, Window};
use genesis_video::ivf::Ivf;
use genesis_video::vp9::{self, Frame};
use genesis_video::webm::WebM;
use sound::{AudioPacket, Sound};

genesis::entry!(main);

/// The bar of controls under the picture.
const BAR: i32 = 56;
const PLAY: u32 = 1;
/// How far ← and → jump.
const JUMP_NS: i64 = 5_000_000_000;

/// A video frame's place in the file.
#[derive(Clone, Copy)]
struct Packet {
    start: usize,
    end: usize,
    time_ns: i64,
    key: bool,
}

struct Player {
    ui: Ui,
    name: String,
    data: Vec<u8>,
    packets: Vec<Packet>,
    duration_ns: i64,
    decoder: vp9::Decoder,
    /// The next packet to decode.
    next: usize,
    /// What's on screen, and its time.
    frame: Option<Arc<Frame>>,
    frame_ns: i64,
    playing: bool,
    /// Playback's clock: at uptime `clock_ms`, the video was at `clock_ns`.
    clock_ms: u64,
    clock_ns: i64,
    problem: Option<String>,
    /// Decoding speed: frames, and processor cycles spent.
    decoded: u64,
    decode_cycles: u64,
    /// Cycles per millisecond, measured as we go.
    started: (u64, u64),
    /// The picture converted for the window: its rectangle and pixels.
    picture: Option<(Rect, Vec<u32>)>,
    reported: bool,
    /// The sound, if the file has Opus sound and there's a sound card.
    sound: Option<Sound>,
    /// How far behind the sound each frame was shown: frames measured,
    /// the total and the worst (ms), and when to print the next sample.
    sync_frames: u64,
    sync_total_ms: i64,
    sync_worst_ms: i64,
    sync_next_log_ns: i64,
}

fn main() {
    let mut argument = genesis::args().trim().to_string();
    let bench = argument.starts_with("--bench");
    if bench {
        argument = argument["--bench".len()..].trim().to_string();
    }
    let window = match Window::new("Video", 1280, 776) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("video: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.set_resizable(480, 320);
    let mut p = Player {
        ui: Ui::new(window),
        name: String::new(),
        data: Vec::new(),
        packets: Vec::new(),
        duration_ns: 0,
        decoder: vp9::Decoder::new(),
        next: 0,
        frame: None,
        frame_ns: 0,
        playing: false,
        clock_ms: 0,
        clock_ns: 0,
        problem: None,
        decoded: 0,
        decode_cycles: 0,
        started: (genesis::uptime_ms(), genesis::cycles()),
        picture: None,
        reported: false,
        sound: None,
        sync_frames: 0,
        sync_total_ms: 0,
        sync_worst_ms: 0,
        sync_next_log_ns: 0,
    };
    p.open(&argument);
    if bench {
        p.bench();
        return;
    }
    p.draw();
    loop {
        // Events: wait for one when there's nothing to play.
        let event = if p.playing { p.ui.poll_event() } else { Some(p.ui.next_event()) };
        if let Some(event) = event {
            match event {
                Event::Close => break,
                Event::Key(key) => p.key(key.code),
                Event::MouseDown { x, y } if y >= p.ui.height() - BAR => p.click_bar(x, y),
                Event::Resize { .. } => p.picture = None,
                _ => {}
            }
            p.draw();
            continue;
        }
        p.tick();
    }
    p.report();
}

impl Player {
    fn open(&mut self, argument: &str) {
        let mut name = argument.to_string();
        if name.is_empty() {
            name = first_video(".").unwrap_or_default();
            if name.is_empty() {
                self.problem = Some(String::from("No videos here. Open a video (WebM) from Files, or run: video clip.webm"));
                return;
            }
        }
        self.name = name.rsplit('/').next().unwrap_or(&name).to_string();
        self.ui.window().set_title(&format!("{} – Video", self.name));
        let loaded = if name.starts_with("http://") || name.starts_with("https://") {
            genesis::net::fetch(&name).map_err(|e| e.message().to_string()).and_then(http_body)
        } else {
            genesis::read_file(&name).map_err(|e| e.message().to_string())
        };
        match loaded {
            Ok(data) => self.data = data,
            Err(problem) => {
                self.problem = Some(format!("Can't open {}: {problem}.", self.name));
                return;
            }
        }
        if let Err(problem) = self.index() {
            self.problem = Some(format!("Can't play {}: {problem}.", self.name));
            return;
        }
        // Show the first frame and start.
        self.decode_next(true);
        self.play();
    }

    /// Lists the video frames in the file.
    fn index(&mut self) -> Result<(), &'static str> {
        let base = self.data.as_ptr() as usize;
        let at = |d: &[u8]| d.as_ptr() as usize - base;
        if self.data.starts_with(b"DKIF") {
            let ivf = Ivf::new(&self.data)?;
            if &ivf.fourcc != b"VP90" {
                return Err("only VP9 video is supported");
            }
            let (num, den) = (ivf.timebase_num.max(1) as i64, ivf.timebase_den.max(1) as i64);
            for f in ivf {
                let key = f.data.first().is_some_and(|b| b & 0x04 == 0 && b & 0x08 == 0);
                let time_ns = f.timestamp as i64 * num * 1_000_000_000 / den;
                self.packets.push(Packet { start: at(f.data), end: at(f.data) + f.data.len(), time_ns, key });
            }
        } else {
            let mut webm = WebM::new(&self.data)?;
            let track = webm.video_track().ok_or("there's no video in it")?.clone();
            if track.codec != "V_VP9" {
                return Err(if track.codec == "V_AV1" { "AV1 video isn't supported yet" } else { "only VP9 video is supported" });
            }
            // Sound, if it's Opus (other kinds play silently).
            let audio = webm.audio_track().filter(|t| t.codec == "A_OPUS").cloned();
            if let Some(a) = &audio {
                match Sound::new(a.codec_private, a.codec_delay_ns, a.seek_preroll_ns) {
                    Ok(sound) => self.sound = Some(sound),
                    Err(problem) => genesis::println!("video: playing without sound: {problem}"),
                }
            }
            while let Some(p) = webm.next_packet() {
                if p.track == track.number {
                    self.packets.push(Packet { start: at(p.data), end: at(p.data) + p.data.len(), time_ns: p.time_ns, key: p.keyframe });
                } else if let (Some(a), Some(sound)) = (&audio, &mut self.sound) {
                    if p.track == a.number {
                        sound.packets.push(AudioPacket { start: at(p.data), end: at(p.data) + p.data.len(), time_ns: p.time_ns });
                    }
                }
            }
            self.duration_ns = webm.duration_ns.unwrap_or(0) as i64;
        }
        if self.packets.is_empty() {
            return Err("there are no video frames in it");
        }
        let last = self.packets[self.packets.len() - 1].time_ns;
        let step = if self.packets.len() > 1 { (last - self.packets[0].time_ns) / (self.packets.len() as i64 - 1) } else { 33_000_000 };
        self.duration_ns = self.duration_ns.max(last + step);
        Ok(())
    }

    /// Decodes the next packet; with `show`, puts its frame on screen.
    fn decode_next(&mut self, show: bool) -> bool {
        let Some(&packet) = self.packets.get(self.next) else { return false };
        self.next += 1;
        let start = genesis::cycles();
        let result = self.decoder.decode(&self.data[packet.start..packet.end]);
        self.decode_cycles += genesis::cycles() - start;
        match result {
            Ok(Some(frame)) => {
                self.decoded += 1;
                self.frame_ns = packet.time_ns;
                if show {
                    self.frame = Some(frame);
                    self.picture = None;
                }
            }
            Ok(None) => {}
            Err(problem) => {
                self.problem = Some(format!("The video is damaged: {problem}."));
                self.playing = false;
            }
        }
        true
    }

    /// The media time now: the sound's, when it's playing; else kept by
    /// the system clock, carrying on from the sound's last reading.
    fn now_ns(&mut self) -> i64 {
        if let Some(sound) = &self.sound {
            if let Some(t) = sound.clock_ns() {
                if !sound.finished() {
                    self.clock_ms = genesis::uptime_ms();
                    self.clock_ns = t;
                    return t;
                }
            }
        }
        self.clock_ns + (genesis::uptime_ms() - self.clock_ms) as i64 * 1_000_000
    }

    fn feed_sound(&mut self) {
        if let Some(sound) = &mut self.sound {
            sound.feed(&self.data);
        }
    }

    fn play(&mut self) {
        if self.problem.is_some() || self.packets.is_empty() {
            return;
        }
        if self.next >= self.packets.len() {
            self.seek(0);
        }
        self.playing = true;
        self.clock_ms = genesis::uptime_ms();
        self.clock_ns = self.frame_ns;
        if let Some(sound) = &mut self.sound {
            sound.start(self.frame_ns);
        }
        self.feed_sound();
    }

    /// Plays on: shows the frame that's due, or waits for it.
    fn tick(&mut self) {
        self.feed_sound();
        if self.next >= self.packets.len() {
            // The picture's done; let the sound finish.
            if self.sound.as_ref().is_some_and(|s| s.working && !s.finished()) {
                genesis::sleep(10);
                return;
            }
            self.playing = false;
            self.report();
            self.draw();
            return;
        }
        let due = self.packets[self.next].time_ns;
        let now = self.now_ns();
        if due > now {
            genesis::sleep(((due - now) / 1_000_000).clamp(1, 10) as u64);
            return;
        }
        // Behind: decode without showing until caught up (every frame must
        // be decoded, as later ones are built from it), but show at least
        // every fourth.
        let mut skipped = 0;
        while self.next + 1 < self.packets.len() && self.packets[self.next + 1].time_ns <= now && skipped < 3 {
            self.decode_next(false);
            self.feed_sound();
            skipped += 1;
        }
        self.decode_next(true);
        if self.problem.is_none() {
            self.draw();
            self.measure_sync();
        }
    }

    /// Notes how far behind the sound the frame just shown is.
    fn measure_sync(&mut self) {
        let Some(heard) = self.sound.as_ref().and_then(|s| s.clock_ns()) else { return };
        let late_ms = (heard - self.frame_ns) / 1_000_000;
        self.sync_frames += 1;
        self.sync_total_ms += late_ms;
        if late_ms.abs() > self.sync_worst_ms.abs() {
            self.sync_worst_ms = late_ms;
        }
        if self.frame_ns >= self.sync_next_log_ns {
            self.sync_next_log_ns = self.frame_ns + 2_000_000_000;
            genesis::println!("video: picture at {} ms shown while the sound was at {} ms", self.frame_ns / 1_000_000, heard / 1_000_000);
        }
    }

    /// Jumps to `target_ns`: decodes from the keyframe before it.
    fn seek(&mut self, target_ns: i64) {
        let target_ns = target_ns.clamp(0, self.duration_ns);
        let target = self.packets.iter().rposition(|p| p.time_ns <= target_ns).unwrap_or(0);
        let key = self.packets[..=target].iter().rposition(|p| p.key).unwrap_or(0);
        self.decoder = vp9::Decoder::new();
        self.next = key;
        while self.next < target {
            self.decode_next(false);
        }
        self.decode_next(true);
        self.clock_ms = genesis::uptime_ms();
        self.clock_ns = self.frame_ns;
        if self.playing {
            if let Some(sound) = &mut self.sound {
                sound.start(self.frame_ns);
            }
            self.feed_sound();
        }
    }

    fn key(&mut self, code: u8) {
        match code {
            b' ' | b'k' => self.toggle(),
            keys::LEFT => self.seek(self.frame_ns - JUMP_NS),
            keys::RIGHT => self.seek(self.frame_ns + JUMP_NS),
            keys::HOME => self.seek(0),
            _ => {}
        }
    }

    fn toggle(&mut self) {
        if self.playing {
            self.playing = false;
            if let Some(sound) = &mut self.sound {
                sound.stop();
            }
        } else {
            self.play();
        }
    }

    fn click_bar(&mut self, x: i32, y: i32) {
        let track = self.track_rect();
        if track.inset(-8).contains((x, y)) && self.duration_ns > 0 {
            let fraction = ((x - track.x) as i64).clamp(0, track.w as i64);
            self.seek(self.duration_ns * fraction / track.w.max(1) as i64);
        }
    }

    fn track_rect(&self) -> Rect {
        let w = self.ui.width();
        let y = self.ui.height() - BAR;
        Rect::new(76, y + 26, (w - 76 - 360).max(40), 4)
    }

    /// Decodes the video without waiting or drawing, twice (the first time
    /// also allocates the frames), and reports the second time.
    fn bench(&mut self) {
        self.playing = false;
        while self.problem.is_none() && self.decode_next(false) {}
        self.next = 0;
        self.decoded = 0;
        self.decode_cycles = 0;
        while self.problem.is_none() && self.decode_next(false) {}
        if let Some(problem) = &self.problem {
            genesis::println!("video: {problem}");
        }
        self.report();
    }

    /// Prints how fast decoding went (to the terminal that started us).
    fn report(&mut self) {
        if self.reported || self.decoded == 0 {
            return;
        }
        self.reported = true;
        let (w, h) = self.frame.as_ref().map_or((0, 0), |f| (f.width, f.height));
        genesis::println!(
            "video: {} {w}x{h}: decoded {} frames, {} kcycles each, {} frames/s at {} MHz",
            self.name,
            self.decoded,
            self.decode_cycles / self.decoded / 1000,
            self.decode_fps(),
            self.cycles_per_ms() / 1000
        );
        if let Some(sound) = &self.sound {
            if !sound.working {
                genesis::println!("video: no sound card, so no sound");
            } else if self.sync_frames > 0 {
                genesis::println!(
                    "video: Opus sound, {} channels; the picture followed the sound by {} ms on average, at worst {} ms ({} frames)",
                    sound.channels,
                    self.sync_total_ms / self.sync_frames as i64,
                    self.sync_worst_ms,
                    self.sync_frames
                );
            }
        }
    }

    /// The cycle counter's speed: from the processor's crystal clock and
    /// ratio if it says (leaf 0x15: 2688 MHz on the Victus's i7-12650H,
    /// whose base speed, leaf 0x16, is 2300), else its base speed, else
    /// measured against the clock.
    fn cycles_per_ms(&self) -> u64 {
        use core::arch::x86_64::__cpuid;
        let max = __cpuid(0).eax;
        if max >= 0x15 {
            let l = __cpuid(0x15);
            if l.eax != 0 && l.ebx != 0 && l.ecx != 0 {
                return l.ecx as u64 * l.ebx as u64 / l.eax as u64 / 1000;
            }
        }
        if max >= 0x16 {
            let mhz = __cpuid(0x16).eax as u64 & 0xffff;
            if mhz > 0 {
                return mhz * 1000;
            }
        }
        let ms = genesis::uptime_ms() - self.started.0;
        ((genesis::cycles() - self.started.1) / ms.max(1)).max(1)
    }

    fn decode_fps(&self) -> u64 {
        self.decoded * 1000 / (self.decode_cycles / self.cycles_per_ms()).max(1)
    }

    fn draw(&mut self) {
        let p = self.ui.palette();
        let (w, h) = (self.ui.width(), self.ui.height());
        let area = Rect::new(0, 0, w, h - BAR);
        self.ui.window().fill_rect(area.x, area.y, area.w, area.h, Color::BLACK);
        if let Some(problem) = self.problem.clone() {
            let x = (w - fonts::BODY.width(&problem) as i32) / 2;
            self.ui.text(x.max(8), area.h / 2 - 10, &problem, &fonts::BODY, Color(200, 200, 200));
        } else {
            self.draw_picture(area);
        }

        // The control bar.
        let y = h - BAR;
        self.ui.window().fill_rect(0, y, w, BAR, p.chrome);
        self.ui.window().fill_rect(0, y, w, 1, p.stroke);
        self.ui.set_enabled(self.problem.is_none() && !self.packets.is_empty());
        let label = if self.playing { "Pause" } else { "Play" };
        if self.ui.button(PLAY, Rect::new(10, y + 12, 56, 32), label, Style::Normal) {
            self.toggle();
        }
        self.ui.set_enabled(true);
        // Progress: a thin track, filled up to now.
        let track = self.track_rect();
        self.ui.window().fill_round_rect(track.x, track.y, track.w, track.h, 2, p.stroke_strong);
        if self.duration_ns > 0 {
            let filled = (track.w as i64 * self.frame_ns.clamp(0, self.duration_ns) / self.duration_ns) as i32;
            self.ui.window().fill_round_rect(track.x, track.y, filled.max(4), track.h, 2, p.accent);
            self.ui.window().fill_circle(track.x + filled, track.y + 2, 6, p.accent);
        }
        let time = format!("{} / {}", clock(self.frame_ns), clock(self.duration_ns));
        let name = ellipsize(&fonts::CAPTION, &self.name, (track.w as usize).max(40));
        self.ui.text(track.x, y + 6, &name, &fonts::CAPTION, p.text_secondary);
        let tx = track.right() + 16;
        self.ui.text(tx, y + 10, &time, &fonts::BODY, p.text);
        if let Some(f) = &self.frame {
            let sound = match &self.sound {
                Some(s) if s.working => if s.channels == 1 { " · Opus mono" } else { " · Opus stereo" },
                Some(_) => " · no sound card",
                None => "",
            };
            let info = format!("{}×{} · VP9{sound} · decodes at {} fps", f.width, f.height, self.decode_fps());
            self.ui.text(tx, y + 30, &info, &fonts::CAPTION, p.text_secondary);
        }
        self.ui.present();
    }

    fn draw_picture(&mut self, area: Rect) {
        let Some(frame) = self.frame.clone() else { return };
        // Fit, keeping the shape.
        let (fw, fh) = (frame.width as i64, frame.height as i64);
        let (mut dw, mut dh) = (area.w as i64, area.w as i64 * fh / fw);
        if dh > area.h as i64 {
            dh = area.h as i64;
            dw = area.h as i64 * fw / fh;
        }
        let rect = Rect::new(area.x + (area.w - dw as i32) / 2, area.y + (area.h - dh as i32) / 2, dw as i32, dh as i32);
        if self.picture.as_ref().is_none_or(|(r, _)| *r != rect) {
            self.picture = Some((rect, convert(&frame, rect.w as usize, rect.h as usize)));
        }
        let (rect, pixels) = self.picture.as_ref().unwrap();
        let rect = *rect;
        let stride = self.ui.width() as usize;
        let window = self.ui.window().pixels();
        for row in 0..rect.h as usize {
            let at = (rect.y as usize + row) * stride + rect.x as usize;
            window[at..at + rect.w as usize].copy_from_slice(&pixels[row * rect.w as usize..(row + 1) * rect.w as usize]);
        }
    }
}

/// "1:05" or "1:02:03".
fn clock(ns: i64) -> String {
    let s = ns.max(0) / 1_000_000_000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// An HTTP response's body, if it says 200.
fn http_body(response: Vec<u8>) -> Result<Vec<u8>, String> {
    let end = response.windows(4).position(|w| w == b"\r\n\r\n").ok_or("the server's answer was damaged")?;
    let status = core::str::from_utf8(&response[..end]).unwrap_or("").lines().next().unwrap_or("").to_string();
    if !status.split(' ').nth(1).is_some_and(|code| code == "200") {
        return Err(format!("the server said {status}"));
    }
    Ok(response[end + 4..].to_vec())
}

fn first_video(folder: &str) -> Option<String> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut names: Vec<String> = genesis::list(folder, &mut buffer)
        .ok()?
        .filter(|e| !e.is_dir && (e.name.to_ascii_lowercase().ends_with(".webm") || e.name.to_ascii_lowercase().ends_with(".ivf")))
        .map(|e| e.name.to_string())
        .collect();
    names.sort();
    names.into_iter().next()
}

/// The frame scaled to `w` by `h` window pixels (0x00RRGGBB): each pixel
/// takes the nearest source pixel, converted from YUV with the stream's
/// colour matrix.
fn convert(frame: &Frame, w: usize, h: usize) -> Vec<u32> {
    let m = Matrix::for_frame(frame);
    let mut out = vec![0u32; w * h];
    let xs: Vec<usize> = (0..w).map(|x| (x * frame.width / w).min(frame.width - 1)).collect();
    let [py, pu, pv] = &frame.planes;
    for y in 0..h {
        let sy = (y * frame.height / h).min(frame.height - 1);
        let yrow = &py.data[sy * py.stride..];
        let urow = &pu.data[(sy / 2) * pu.stride..];
        let vrow = &pv.data[(sy / 2) * pv.stride..];
        let row = &mut out[y * w..(y + 1) * w];
        for (o, &sx) in row.iter_mut().zip(&xs) {
            *o = m.rgb(yrow[sx], urow[sx / 2], vrow[sx / 2]);
        }
    }
    out
}

/// YUV to RGB in 16-bit fixed point.
struct Matrix {
    y_scale: i32,
    y_offset: i32,
    r_v: i32,
    g_u: i32,
    g_v: i32,
    b_u: i32,
}

impl Matrix {
    fn for_frame(frame: &Frame) -> Matrix {
        // Kr and Kb (x 10000) of BT.601, BT.709 and BT.2020.
        let (kr, kb) = match frame.color_space {
            1 | 3 => (2990, 1140),
            2 | 4 => (2126, 722),
            5 => (2627, 593),
            // Unknown: the usual guess by size.
            _ if frame.height >= 720 => (2126, 722),
            _ => (2990, 1140),
        };
        let kg = 10000 - kr - kb;
        // Chroma's range: 224 of 255 in studio range.
        let (y_scale, y_offset, c_scale) =
            if frame.full_range { (65536, 0, 65536i64) } else { (255 * 65536 / 219, 16, 255 * 65536 / 224) };
        let f = |v: i64| (v * c_scale / 10000) as i32;
        Matrix {
            y_scale,
            y_offset,
            r_v: f(2 * (10000 - kr as i64)),
            b_u: f(2 * (10000 - kb as i64)),
            g_u: f(2 * (10000 - kb as i64) * kb as i64 / kg as i64),
            g_v: f(2 * (10000 - kr as i64) * kr as i64 / kg as i64),
        }
    }

    #[inline(always)]
    fn rgb(&self, y: u8, u: u8, v: u8) -> u32 {
        let y = (y as i32 - self.y_offset) * self.y_scale + 32768;
        let (u, v) = (u as i32 - 128, v as i32 - 128);
        let r = ((y + self.r_v * v) >> 16).clamp(0, 255) as u32;
        let g = ((y - self.g_u * u - self.g_v * v) >> 16).clamp(0, 255) as u32;
        let b = ((y + self.b_u * u) >> 16).clamp(0, 255) as u32;
        r << 16 | g << 8 | b
    }
}
