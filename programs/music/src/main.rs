//! Music: plays the songs in a folder, one after another. FLAC, WAV and
//! Opus (in Ogg), decoded by `genesis-audio` and changed to the sound
//! card's 48 kHz. `music song.flac` plays a song (and lists its folder),
//! `music folder` lists one; with neither, /data/Music (or /data).
//! Space plays and pauses, ← and → jump 5 seconds, Enter or a double-click
//! plays the song chosen; a song dropped on the window plays.
//!
//! A thread of its own (`sound`) decodes and keeps the sound card fed, so
//! drawing the window, however slow, never leaves a gap; the window's
//! thread tells it what to play through `DECK`.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use genesis::gui::{fonts, keys};
use genesis::ui::{ListState, Rect, Style, Ui};
use genesis::sync::{Condvar, Mutex};
use genesis::{Event, Window};
use genesis_audio::music::{self, RATE, Song};

genesis::entry!(main);

/// How much is kept queued for the sound card: 0.3 seconds (writing waits
/// past half a second).
const AHEAD_FRAMES: usize = RATE as usize * 3 / 10;

/// What the sound thread plays; the window's thread changes it.
struct Deck {
    song: Option<Song>,
    playing: bool,
    /// Drop what's queued before going on (a new song, a seek, a pause).
    flush: bool,
    /// The place (ms) the sound queued since was decoded from, and how
    /// many frames have been queued since.
    from_ms: u64,
    queued: u64,
    /// Decoding has reached the song's end.
    decoded_all: bool,
    /// Where the song being heard is (ms).
    heard_ms: u64,
    /// The song has been heard to its end (the window goes on to the next).
    ended: bool,
    no_sound: bool,
    /// Times the queue was found empty mid-song (the sound card went
    /// without), for the log.
    dry: u32,
}

static DECK: Mutex<Deck> = Mutex::new(Deck {
    song: None,
    playing: false,
    flush: false,
    from_ms: 0,
    queued: 0,
    decoded_all: false,
    heard_ms: 0,
    ended: false,
    no_sound: false,
    dry: 0,
});

/// Tells the sound thread that there's something to do: `playing` or `flush`
/// was set.
static CHANGED: Condvar = Condvar::new();
/// How often the sound thread looks while playing, and the window's (for the
/// song's end), in milliseconds. (0.3 s are queued: each look wakes the
/// processor, which a battery feels.)
const LOOK_MS: u64 = 50;

/// The sound thread: keeps 0.3 s queued while playing.
fn sound() {
    let mut pcm = Vec::new();
    let mut deck = DECK.lock();
    loop {
        if deck.flush {
            genesis::audio::flush();
            deck.flush = false;
        }
        if deck.playing {
            feed(&mut deck, &mut pcm);
        }
        deck = match deck.playing {
            true => CHANGED.wait_timeout(deck, LOOK_MS).0,
            false => CHANGED.wait_while(deck, |deck| !deck.playing && !deck.flush),
        };
    }
}

fn feed(deck: &mut Deck, pcm: &mut Vec<i16>) {
    loop {
        let pending = match genesis::audio::pending() {
            Ok(pending) => pending / 2,
            Err(_) => {
                (deck.no_sound, deck.playing) = (true, false);
                return;
            }
        };
        deck.heard_ms = deck.from_ms + deck.queued.saturating_sub(pending as u64) * 1000 / RATE as u64;
        if deck.decoded_all {
            if pending == 0 {
                (deck.ended, deck.playing) = (true, false);
                if deck.dry > 0 {
                    genesis::println!("music: the sound card went without {} times in that song", deck.dry);
                }
                deck.dry = 0;
            }
            return;
        }
        if pending == 0 && deck.queued > 0 {
            deck.dry += 1;
        }
        if pending >= AHEAD_FRAMES {
            return;
        }
        let Some(song) = deck.song.as_mut() else { return };
        pcm.clear();
        if !song.decode(pcm) {
            deck.decoded_all = true;
        }
        if !pcm.is_empty() {
            if genesis::audio::play(pcm).is_err() {
                (deck.no_sound, deck.playing) = (true, false);
                return;
            }
            deck.queued += (pcm.len() / 2) as u64;
        }
    }
}

/// What's shown about the song playing.
struct NowPlaying {
    title: String,
    detail: String,
    duration: Option<u64>,
}
/// The now-playing panel along the bottom.
const PANEL: i32 = 150;
const LIST: u32 = 1;
const PREVIOUS: u32 = 2;
const PLAY: u32 = 3;
const NEXT: u32 = 4;
const SEEK: u32 = 5;

struct Player {
    ui: Ui,
    folder: String,
    songs: Vec<String>,
    list: ListState,
    /// The song playing or paused: its place in `songs`, and about it.
    current: Option<usize>,
    now: Option<NowPlaying>,
    problem: Option<String>,
    /// Where the button last went down (for the seek bar).
    pressed_x: i32,
    title: String,
}

fn main() {
    let window = match Window::new("Music", 820, 560) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("music: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.set_resizable(520, 380);
    window.take_files();
    let mut player = Player {
        ui: Ui::new(window),
        folder: String::new(),
        songs: Vec::new(),
        list: ListState::new(None),
        current: None,
        now: None,
        problem: None,
        pressed_x: 0,
        title: String::new(),
    };
    drop(genesis::thread::spawn(sound));
    let argument = genesis::args().trim().to_string();
    player.open(&argument);
    // (The list takes the arrow keys and Enter.)
    player.ui.focus(LIST);
    player.draw();
    let mut drawn_at = genesis::uptime_ms();
    loop {
        // The song ended: the next one.
        let (playing, ended, no_sound) = {
            let mut deck = DECK.lock();
            (deck.playing, core::mem::take(&mut deck.ended), deck.no_sound)
        };
        if ended {
            player.finished();
        }
        if no_sound && player.problem.is_none() {
            player.problem = Some(String::from("There's no sound card to play on."));
        }
        let event = if playing || ended { player.ui.wait_event(LOOK_MS) } else { Some(player.ui.next_event()) };
        match event {
            Some(Event::Close) => break,
            Some(event) => {
                player.handle(event);
                player.draw();
                drawn_at = genesis::uptime_ms();
            }
            None => {
                // Playing: the time and the bar move on.
                if genesis::uptime_ms() - drawn_at >= 250 {
                    player.draw();
                    drawn_at = genesis::uptime_ms();
                }
            }
        }
    }
    let mut deck = DECK.lock();
    (deck.playing, deck.flush) = (false, true);
    CHANGED.notify_one();
}

/// "/data/Music/song.flac" as ("/data/Music", "song.flac").
fn split(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some(("", name)) => (String::from("/"), name.to_string()),
        Some((folder, name)) => (folder.to_string(), name.to_string()),
        None => (String::from("."), path.to_string()),
    }
}

/// 83 seconds as "1:23".
fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

impl Player {
    /// Opens what it was started with: a song (playing it), a folder, or
    /// the Music folder.
    fn open(&mut self, argument: &str) {
        let mut buffer = alloc::vec![0u8; 4096];
        let is_folder = |path: &str, buffer: &mut [u8]| genesis::list(path, buffer).is_ok();
        if argument.is_empty() {
            let folder = if is_folder("/data/Music", &mut buffer) { "/data/Music" } else { "/data" };
            self.list_folder(folder);
        } else if is_folder(argument, &mut buffer) {
            self.list_folder(argument);
        } else {
            self.play_path(argument);
        }
    }

    /// Lists the songs in `folder`.
    fn list_folder(&mut self, folder: &str) {
        let mut buffer = alloc::vec![0u8; 64 * 1024];
        self.songs = match genesis::list(folder, &mut buffer) {
            Ok(entries) => entries.filter(|e| !e.is_dir && music::is_song(e.name)).map(|e| e.name.to_string()).collect(),
            Err(_) => Vec::new(),
        };
        self.songs.sort_by_key(|name| name.to_lowercase());
        self.folder = folder.to_string();
        self.list = ListState::new(if self.songs.is_empty() { None } else { Some(0) });
        if self.songs.is_empty() && self.now.is_none() {
            self.problem = Some(format!("No songs in {folder}. Open one from Files, or drop one here."));
        }
    }

    /// Plays the song at `path`, listing its folder if it's another.
    fn play_path(&mut self, path: &str) {
        let (folder, name) = split(path);
        if folder != self.folder || !self.songs.iter().any(|s| *s == name) {
            self.list_folder(&folder);
            if !self.songs.iter().any(|s| *s == name) {
                self.songs.push(name.clone());
            }
        }
        if let Some(index) = self.songs.iter().position(|s| *s == name) {
            self.play(index);
        }
    }

    fn path(&self, index: usize) -> String {
        match self.folder.as_str() {
            "/" => format!("/{}", self.songs[index]),
            folder => format!("{folder}/{}", self.songs[index]),
        }
    }

    /// Plays song `index` from its start.
    fn play(&mut self, index: usize) {
        (self.current, self.problem) = (Some(index), None);
        self.list.selected = Some(index);
        let name = self.songs[index].clone();
        let song = genesis::read_file(&self.path(index)).map_err(|problem| format!("Can't open {name}: {problem}.")).and_then(|data| Song::open(data).map_err(|problem| format!("Can't play {name}: {problem}.")));
        let mut deck = DECK.lock();
        (deck.playing, deck.flush, deck.from_ms, deck.queued, deck.decoded_all, deck.heard_ms, deck.ended) = (false, true, 0, 0, false, 0, false);
        match song {
            Ok(song) => {
                let title = song.tags.title.clone().unwrap_or_else(|| name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem).to_string());
                let detail = match &song.tags.artist {
                    Some(artist) => format!("{artist} · {}", song.describe()),
                    None => song.describe(),
                };
                self.now = Some(NowPlaying { title, detail, duration: song.duration_ms() });
                deck.song = Some(song);
                deck.playing = true;
            }
            Err(problem) => {
                (self.now, deck.song, self.problem) = (None, None, Some(problem));
            }
        }
        CHANGED.notify_one();
    }

    /// Where the song being heard is, in ms.
    fn heard_ms(&self) -> u64 {
        DECK.lock().heard_ms
    }

    /// The song ended: the next one, or stop at the last (back at its start).
    fn finished(&mut self) {
        match self.current {
            Some(index) if index + 1 < self.songs.len() => self.play(index + 1),
            _ => self.seek(0),
        }
    }

    /// Goes to `ms` into the song (playing on if it was).
    fn seek(&mut self, ms: u64) {
        let mut deck = DECK.lock();
        let Some(song) = deck.song.as_mut() else { return };
        let ms = song.duration_ms().map_or(ms, |d| ms.min(d.saturating_sub(1)));
        song.seek_ms(ms);
        (deck.flush, deck.from_ms, deck.queued, deck.decoded_all, deck.heard_ms) = (true, ms, 0, false, ms);
        CHANGED.notify_one();
    }

    fn toggle(&mut self) {
        let (has_song, playing) = {
            let deck = DECK.lock();
            (deck.song.is_some(), deck.playing)
        };
        if !has_song {
            if let Some(index) = self.list.selected.or(self.current) {
                self.play(index);
            }
            return;
        }
        if playing {
            // What's queued is dropped; playing again starts from what was
            // heard.
            let heard = self.heard_ms();
            DECK.lock().playing = false;
            self.seek(heard);
        } else {
            DECK.lock().playing = true;
            CHANGED.notify_one();
        }
    }

    fn step(&mut self, by: isize) {
        let Some(index) = self.current.or(self.list.selected) else { return };
        // Back within the first 3 seconds: the song before; later: this
        // one's start.
        if by < 0 && self.now.is_some() && self.heard_ms() > 3000 {
            self.seek(0);
            return;
        }
        let next = index as isize + by;
        if next >= 0 && (next as usize) < self.songs.len() {
            self.play(next as usize);
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::MouseDown { x, .. } => self.pressed_x = x,
            Event::Drop { .. } => {
                if let Some(path) = self.ui.window().dropped() {
                    if music::is_song(&path) {
                        self.play_path(&path);
                    } else {
                        let (_, name) = split(&path);
                        self.problem = Some(format!("{name} isn't a song."));
                    }
                }
            }
            _ => {}
        }
    }

    /// Draws the window, acting on whatever was clicked or typed.
    fn draw(&mut self) {
        let p = self.ui.palette();
        let (width, height) = (self.ui.width(), self.ui.height());
        self.ui.clear(p.layer);

        // The songs.
        let heading = if self.songs.is_empty() { self.folder.clone() } else { format!("{} — {} song{}", self.folder, self.songs.len(), if self.songs.len() == 1 { "" } else { "s" }) };
        self.ui.text(20, 16, &heading, &fonts::CAPTION, p.text_secondary);
        let kinds: Vec<String> = self.songs.iter().map(|s| s.rsplit('.').next().unwrap_or("").to_ascii_uppercase()).collect();
        let rows: Vec<(&str, &str)> = self.songs.iter().zip(kinds.iter()).map(|(s, k)| (s.as_str(), k.as_str())).collect();
        let list = Rect::new(12, 40, width - 24, height - PANEL - 52);
        if let Some(index) = self.ui.list(LIST, list, &rows, &mut self.list) {
            self.play(index);
        }

        // Now playing.
        let top = height - PANEL;
        self.ui.window().fill_rect(0, top, width, 1, p.stroke);
        let (name, detail) = match &self.now {
            Some(now) => (now.title.clone(), now.detail.clone()),
            None => (String::from("Nothing playing"), String::from("Choose a song, then press Play")),
        };
        self.ui.text_any(24, top + 18, &name, &fonts::SUBTITLE, p.text);
        self.ui.text_any(24, top + 48, &detail, &fonts::UI, p.text_secondary);
        if let Some(problem) = &self.problem {
            let problem = problem.clone();
            self.ui.text_any(24, top + 72, &problem, &fonts::UI, p.text);
        }

        // The bar: how far through, clickable.
        let (heard, playing) = {
            let deck = DECK.lock();
            (if deck.song.is_some() { deck.heard_ms } else { 0 }, deck.playing)
        };
        let duration = self.now.as_ref().and_then(|n| n.duration);
        let bar = Rect::new(24, top + 98, width - 48 - 260, 18);
        let window = self.ui.window();
        window.fill_round_rect(bar.x, bar.y + 7, bar.w, 4, 2, p.stroke_strong);
        if let Some(total) = duration.filter(|&d| d > 0) {
            let filled = (bar.w as u64 * heard.min(total) / total) as i32;
            window.fill_round_rect(bar.x, bar.y + 7, filled, 4, 2, p.accent);
            window.fill_round_rect(bar.x + filled - 6, bar.y + 3, 12, 12, 6, p.accent);
        }
        if self.ui.area(SEEK, bar)
            && let Some(total) = duration
        {
            let at = (self.pressed_x - bar.x).clamp(0, bar.w) as u64;
            self.seek(total * at / bar.w.max(1) as u64);
        }
        let times = format!("{} / {}", clock(heard), duration.map_or(String::from("–"), clock));
        self.ui.text(bar.x, top + 120, &times, &fonts::CAPTION, p.text_secondary);

        // Previous, play or pause, next.
        let (bx, by) = (width - 24 - 236, top + 88);
        if self.ui.button(PREVIOUS, Rect::new(bx, by, 72, 36), "Back", Style::Normal) {
            self.step(-1);
        }
        let play_label = if playing { "Pause" } else { "Play" };
        if self.ui.button(PLAY, Rect::new(bx + 80, by, 76, 36), play_label, Style::Primary) {
            self.toggle();
        }
        if self.ui.button(NEXT, Rect::new(bx + 164, by, 72, 36), "Next", Style::Normal) {
            self.step(1);
        }

        // Keys the list doesn't take.
        if self.ui.take_key(b' ') {
            self.toggle();
        }
        if self.ui.take_key(keys::LEFT) {
            let heard = self.heard_ms();
            self.seek(heard.saturating_sub(5000));
        }
        if self.ui.take_key(keys::RIGHT) {
            let heard = self.heard_ms();
            self.seek(heard + 5000);
        }

        let title = match (&self.now, self.current) {
            (Some(_), Some(index)) => format!("{} – Music", self.songs[index]),
            _ => String::from("Music"),
        };
        if title != self.title {
            self.ui.window().set_title(&title);
            self.title = title;
        }
        self.ui.present();
    }
}
