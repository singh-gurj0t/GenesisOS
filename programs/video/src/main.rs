//! Video: plays VP9 and AV1 video from WebM (and IVF) files, fitted to the
//! window, with Opus sound.
//!
//! Space (or the button) plays and pauses; ← and → jump 5 seconds; Home goes
//! back to the start; clicking the bar under the picture jumps there. With
//! sound, the sound card keeps time and the picture follows it.
//!
//!   video                      the first video in the current folder
//!   video clip.webm            that file
//!   video http://host/x.webm   a WebM from the web, streamed as it plays
//!                              (other files from the web: up to 64 MB)
//!   video --bench clip.webm    decode every frame as fast as it can (twice,
//!                              timing the second), print the speed, quit

#![no_std]
#![no_main]

extern crate alloc;

mod decoder;
mod media;
mod sound;
mod threads;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use genesis::gui::{ellipsize, fonts, keys};
use genesis::ui::{Rect, Style, Ui};
use genesis::{Color, Event, Window};
use decoder::{Codec, Decoder, Picture};
use media::Media;
use sound::Sound;

genesis::entry!(main);

/// The bar of controls under the picture.
const BAR: i32 = 56;
const PLAY: u32 = 1;
/// How far ← and → jump.
const JUMP_NS: i64 = 5_000_000_000;

struct Player {
    ui: Ui,
    name: String,
    /// Where the frames and sound come from (None if it couldn't be opened).
    media: Option<Media>,
    duration_ns: i64,
    decoder: Decoder,
    /// The next video packet to decode.
    next: u64,
    /// Waiting for the network: the frame that's due hasn't arrived.
    buffering: bool,
    /// What's on screen, and its time.
    frame: Option<Picture>,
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
    window.take_files();
    let mut p = Player {
        ui: Ui::new(window),
        name: String::new(),
        media: None,
        duration_ns: 0,
        decoder: Decoder::new(Codec::Vp9, &[]),
        next: 0,
        buffering: false,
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
                Event::Drop { .. } => {
                    if let Some(path) = p.ui.window().dropped() {
                        p.replace(&path);
                    }
                }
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
    /// Plays another file instead: one dropped on the window.
    fn replace(&mut self, path: &str) {
        self.playing = false;
        (self.sound, self.media) = (None, None);
        (self.frame, self.picture, self.problem) = (None, None, None);
        (self.next, self.frame_ns, self.duration_ns) = (0, 0, 0);
        self.open(path);
    }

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
        // (Show something while a download gets going.)
        self.buffering = true;
        self.draw();
        let media = match Media::open(&name) {
            Ok(media) => media,
            Err(problem) => {
                self.buffering = false;
                self.problem = Some(format!("Can't play {}: {problem}.", self.name));
                return;
            }
        };
        self.buffering = false;
        self.duration_ns = media.duration_ns;
        self.decoder = Decoder::new(media.video_codec, &media.video_private);
        self.next = media.video.start();
        // Sound, if it's Opus (other kinds play silently).
        if let Some(a) = &media.audio_setup {
            match Sound::new(&a.codec_private, a.codec_delay_ns, a.seek_preroll_ns) {
                Ok(sound) => self.sound = Some(sound),
                Err(problem) => genesis::println!("video: playing without sound: {problem}"),
            }
        }
        self.media = Some(media);
        // Show the first frame and start.
        self.decode_next(true);
        self.play();
    }

    /// Decodes the next packet; with `show`, puts its frame on screen.
    /// Waits for the packet if it's on its way; false at the end.
    fn decode_next(&mut self, show: bool) -> bool {
        let Some(media) = self.media.as_mut() else { return false };
        if !media.wait_for(self.next) {
            return false;
        }
        let Some(packet) = media.video.get(self.next) else { return false };
        let time_ns = packet.time_ns;
        let data = media.bytes(packet);
        self.next += 1;
        let start = genesis::cycles();
        let result = self.decoder.decode(data);
        self.decode_cycles += genesis::cycles() - start;
        match result {
            Ok(Some(frame)) => {
                self.decoded += 1;
                self.frame_ns = time_ns;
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
        if let (Some(sound), Some(media)) = (&self.sound, &self.media) {
            if let Some(t) = sound.clock_ns() {
                if !sound.finished(&media.audio) {
                    self.clock_ms = genesis::uptime_ms();
                    self.clock_ns = t;
                    return t;
                }
            }
        }
        self.clock_ns + (genesis::uptime_ms() - self.clock_ms) as i64 * 1_000_000
    }

    fn feed_sound(&mut self) {
        if let (Some(sound), Some(media)) = (&mut self.sound, &self.media) {
            sound.feed(media);
        }
    }

    /// Reads what the network has brought, and lets go of what's played.
    fn pump(&mut self) {
        let next = self.next;
        if let Some(media) = &mut self.media {
            let audio_next = self.sound.as_ref().map_or(media.audio.end(), |s| s.next());
            media.pump(next, audio_next);
        }
    }

    fn start_sound(&mut self) {
        if let (Some(sound), Some(media)) = (&mut self.sound, &self.media) {
            sound.start(self.frame_ns, &media.audio);
        }
        self.feed_sound();
    }

    /// Whether the video has been played to its end.
    fn at_end(&self) -> bool {
        self.media.as_ref().is_none_or(|m| m.video.done && self.next >= m.video.end())
    }

    fn play(&mut self) {
        if self.problem.is_some() || self.media.is_none() {
            return;
        }
        if self.at_end() {
            self.seek(0);
        }
        self.playing = true;
        self.clock_ms = genesis::uptime_ms();
        self.clock_ns = self.frame_ns;
        self.start_sound();
    }

    /// Plays on: shows the frame that's due, or waits for it.
    fn tick(&mut self) {
        self.pump();
        self.feed_sound();
        let Some(media) = &self.media else { return };
        if let Some(problem) = media.problem() {
            self.problem = Some(format!("The video stopped: {problem}."));
            self.playing = false;
            self.draw();
            return;
        }
        let Some(due) = media.video.get(self.next).map(|p| p.time_ns) else {
            if media.video.done {
                // The picture's done; let the sound finish.
                if self.sound.as_ref().is_some_and(|s| s.working && !s.finished(&media.audio)) {
                    genesis::sleep(10);
                    return;
                }
                self.playing = false;
                self.report();
                self.draw();
            } else {
                // The frame that's due is still on its way.
                if !self.buffering {
                    self.buffering = true;
                    self.draw();
                }
                genesis::sleep(5);
            }
            return;
        };
        if self.buffering {
            self.buffering = false;
            self.draw();
        }
        let now = self.now_ns();
        if due > now {
            genesis::sleep(((due - now) / 1_000_000).clamp(1, 10) as u64);
            return;
        }
        // Behind: decode without showing until caught up (every frame must
        // be decoded, as later ones are built from it), but show at least
        // every fourth.
        let mut skipped = 0;
        while self.media.as_ref().and_then(|m| m.video.get(self.next + 1)).is_some_and(|p| p.time_ns <= now) && skipped < 3 {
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

    /// Jumps to `target_ns`: decodes from the keyframe before it (for a
    /// stream, from where the server sends the Cluster that holds it).
    fn seek(&mut self, target_ns: i64) {
        let target_ns = if self.duration_ns > 0 { target_ns.clamp(0, self.duration_ns) } else { target_ns.max(0) };
        let Some(media) = self.media.as_mut() else { return };
        if media.streamed() {
            self.buffering = true;
            self.draw();
        }
        let Some(media) = self.media.as_mut() else { return };
        match media.seek(target_ns) {
            Ok(key) => self.next = key,
            Err(problem) => {
                self.buffering = false;
                genesis::println!("video: can't jump: {problem}");
                return;
            }
        }
        self.decoder.restart();
        // Decode, without showing, the frames before the one at the target.
        loop {
            let Some(media) = self.media.as_mut() else { return };
            if !media.wait_for(self.next + 1) || media.video.get(self.next + 1).is_none_or(|p| p.time_ns > target_ns) {
                break;
            }
            if !self.decode_next(false) {
                break;
            }
        }
        self.decode_next(true);
        self.buffering = false;
        self.clock_ms = genesis::uptime_ms();
        self.clock_ns = self.frame_ns;
        if self.playing {
            self.start_sound();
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
        let Some(media) = self.media.as_mut() else { return };
        match media.seek(0) {
            Ok(key) => self.next = key,
            Err(problem) => {
                genesis::println!("video: {problem}");
                return;
            }
        }
        self.decoder.restart();
        self.decoded = 0;
        self.decode_cycles = 0;
        while self.problem.is_none() && self.decode_next(false) {}
        if let Some(problem) = &self.problem {
            genesis::println!("video: {problem}");
        }
        self.report();
        // Where decoding's time went (with genesis-video's or genesis-av1's
        // `profile` feature).
        let (names, stages): (&[&str], Vec<u64>) = match self.decoder.codec() {
            Codec::Vp9 => (&genesis_video::vp9::profile::STAGES, genesis_video::vp9::profile::cycles().to_vec()),
            Codec::Av1 => (&genesis_av1::profile::STAGES, genesis_av1::profile::cycles().to_vec()),
        };
        let total: u64 = stages.iter().sum();
        if total > 0 {
            let mut line = alloc::string::String::from("video: time in stages:");
            for (name, c) in names.iter().zip(stages) {
                line.push_str(&format!(" {name} {}%", c * 100 / total));
            }
            genesis::println!("{line}");
        }
        // And what showing a frame in a 1280x720 window costs.
        if let Some(frame) = self.frame.clone() {
            let start = genesis::cycles();
            for _ in 0..10 {
                let _ = frame.to_rgb(1280, 720);
            }
            genesis::println!("video: showing a frame at 1280x720 takes {} kcycles", (genesis::cycles() - start) / 10 / 1000);
        }
    }

    /// Prints how fast decoding went (to the terminal that started us).
    fn report(&mut self) {
        if self.reported || self.decoded == 0 {
            return;
        }
        self.reported = true;
        let (w, h) = self.frame.as_ref().map_or((0, 0), |f| f.size());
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
            if self.buffering {
                let text = "Loading…";
                let x = (w - fonts::BODY.width(text) as i32) / 2;
                self.ui.text(x.max(8), area.h / 2 - 10, text, &fonts::BODY, Color(220, 220, 220));
            }
        }

        // The control bar.
        let y = h - BAR;
        self.ui.window().fill_rect(0, y, w, BAR, p.chrome);
        self.ui.window().fill_rect(0, y, w, 1, p.stroke);
        self.ui.set_enabled(self.problem.is_none() && self.media.is_some());
        let label = if self.playing { "Pause" } else { "Play" };
        if self.ui.button(PLAY, Rect::new(10, y + 12, 56, 32), label, Style::Normal) {
            self.toggle();
        }
        self.ui.set_enabled(true);
        // Progress: a thin track, filled up to now.
        let track = self.track_rect();
        self.ui.window().fill_round_rect(track.x, track.y, track.w, track.h, 2, p.stroke_strong);
        if self.duration_ns > 0 {
            // How far a stream has been read ahead, faintly.
            if let Some(until) = self.media.as_ref().and_then(|m| m.buffered_until()) {
                let read = (track.w as i64 * until.clamp(0, self.duration_ns) / self.duration_ns) as i32;
                self.ui.window().fill_round_rect(track.x, track.y, read.max(4), track.h, 2, p.text_secondary);
            }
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
            let (fw, fh) = f.size();
            let info = format!("{fw}×{fh} · {}{sound} · decodes at {} fps", self.decoder.codec().name(), self.decode_fps());
            self.ui.text(tx, y + 30, &info, &fonts::CAPTION, p.text_secondary);
        }
        self.ui.present();
    }

    fn draw_picture(&mut self, area: Rect) {
        let Some(frame) = self.frame.clone() else { return };
        // Fit, keeping the shape.
        let (fw, fh) = frame.size();
        let (fw, fh) = (fw as i64, fh as i64);
        let (mut dw, mut dh) = (area.w as i64, area.w as i64 * fh / fw);
        if dh > area.h as i64 {
            dh = area.h as i64;
            dw = area.h as i64 * fw / fh;
        }
        let rect = Rect::new(area.x + (area.w - dw as i32) / 2, area.y + (area.h - dh as i32) / 2, dw as i32, dh as i32);
        if self.picture.as_ref().is_none_or(|(r, _)| *r != rect) {
            self.picture = Some((rect, frame.to_rgb(rect.w as usize, rect.h as usize)));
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

