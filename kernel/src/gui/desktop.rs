//! The window manager and compositor. It keeps the windows, follows the
//! mouse and keyboard, and draws each frame off-screen before copying it to
//! the screen in one go, so nothing flickers.
//!
//! The look is "Glass" (see `theme`): quiet frosted glass, neutral greys,
//! one accent colour, and everything that grows out of the island black.
//! - Two capsules of frosted glass along the top (`bar`), with the
//!   wallpaper between them: the Genesis mark and the app in front on the
//!   left, the network, volume and date on the right.
//! - The Dynamic Island (`island`), a black pill between them showing the
//!   time, that grows smoothly into a small panel: when you point at it,
//!   while something is happening (an app opening, a drive plugged in, the
//!   network connecting), and while the computer shuts down.
//! - The launcher (`start`), which the island grows into: search, the
//!   apps, the other programs, and Restart and Shut down.
//! - The shelf along the bottom (`dock`): a capsule of glass with the
//!   Genesis mark raised in its middle, the resting apps to its left and the
//!   running ones to its right.
//! - Windows with their buttons in a small capsule at the right of their
//!   title bar, which is frosted glass over the wallpaper in the window in
//!   front, and soft deep shadows. They snap to half the screen or all of
//!   it, dragged to an edge or with the Genesis key and the arrows. A
//!   program that draws its own title bar (Wine's windows) gets only the
//!   shadow and the rounded corners, and asks for the rest (`Request`).
//!
//! Everything that moves does it on springs (see `anim`): windows grow in
//! and shrink away, slide between places, and minimize into the dock. Only
//! the part of the screen that changed is drawn again.

mod bar;
mod bluetooth;
mod carry;
mod dock;
mod island;
mod overview;
mod popup;
mod shelf;
mod start;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};

use super::anim::{self, Spring, lerp};
use super::apps::{self, Action, App, Button, Kind, NewWindow, Placed, Request, edge};
use super::client;
use super::cursor;
use super::icons::{Icon, Symbol};
use super::lock::Lock;
use super::profile::{self, Part};
use super::surface::{BLACK, BODY_STRONG, SUBTITLE, Surface, UI, WHITE, corners, shape};
use super::settings::{self, Settings};
use super::theme::{self, Accent, Appearance, palette};
use super::wallpaper::{self, Look, Scene, Scenery};
use crate::bell::Bell;
use crate::gpu::screen::Frames;
use crate::{accounts, console, fs, gpu, interrupts, keyboard, mouse, net, power, process, rtc, scheduler};

use dock::Dock;
use island::{Island, Notice};
use popup::{Action as MenuAction, Item as MenuItem, Kind2 as PopupKind};
use shelf::Shelf;
use start::Start;

/// The band along the top that the capsules and the island float in;
/// windows stay below it.
const BAR_HEIGHT: i32 = 44;
const WORK_TOP: i32 = BAR_HEIGHT;
/// How far down the capsules (and the island) float, and how tall they are.
const CAPSULE_TOP: i32 = 7;
const CAPSULE_HEIGHT: i32 = 30;
/// The shelf: the size of its icons (they swell to `DOCK_ICON +
/// DOCK_SWELL` under the pointer), the space round them, and how far it
/// floats above the bottom of the screen.
const DOCK_ICON: i32 = 48;
/// How much an icon swells under the pointer.
const DOCK_SWELL: i32 = 26;
const DOCK_PAD: i32 = 11;
const DOCK_GAP: i32 = 8;
const DOCK_MARGIN: i32 = 10;
const DOCK_HEIGHT: i32 = DOCK_ICON + 2 * DOCK_PAD;

const TITLE_HEIGHT: i32 = 38;
const TITLE_ICON: i32 = 16;
const WINDOW_RADIUS: i32 = 12;
/// A window's buttons, in a capsule at the right of its title bar: the
/// size of each, and the capsule's distance from the window's right edge.
const CONTROL_W: i32 = 32;
const CONTROL_H: i32 = 24;
const CONTROL_RIGHT: i32 = 8;
const GRIP: i32 = 16;
const MIN_SIZE: (usize, usize) = (240, 120);
/// Two clicks on a title bar this close together (in timer ticks) maximize.
const DOUBLE_CLICK: u64 = 400 * interrupts::TIMER_HZ / 1000;
/// Up to about 200 frames a second while something moves; the desktop
/// only redraws when something changed, so this costs nothing when nothing
/// does.
const FRAME_MS: u64 = 5;
/// How many frames after the last move or animation the desktop goes on
/// looking every frame. Then it waits by its bell.
const STILL_FRAMES: u32 = 8;
/// How often it looks then all the same (the clock, the battery, pointers
/// resting on buttons, windows whose programs stopped answering).
const STILL_MS: u64 = 100;
/// How long there is between two looks at least while the screen's off.
const DARK_MS: u64 = 50;

/// Rung when there may be something new to show.
static BELL: Bell = Bell::new();
/// It was rung for more than a new picture: something may start to move.
static STIRRED: AtomicBool = AtomicBool::new(false);

/// Tells the desktop that a program has a new picture, or the terminal new
/// words: it shows them at once, and waits again.
pub fn look() {
    BELL.ring();
}

/// Tells the desktop that something else happened: a key, the mouse, a new
/// window, a changed setting, news. What it does may take many frames.
pub fn stir() {
    STIRRED.store(true, SeqCst);
    BELL.ring();
}

/// How far the pointer can reach from its hot spot, in pixels (the arrow
/// goes right and down; the resize arrows go both ways).
const CURSOR_REACH: i32 = 10;
/// How far a window's shadow reaches beyond it.
const HALO: i32 = 62;

/// What starts an app: a built-in one, a program that opens a window, or
/// a program that prints in the terminal.
#[derive(Clone, PartialEq, Eq)]
enum Launch {
    App(Kind),
    Window(&'static str),
    Console(String),
}

/// An app with a name and an icon.
#[derive(Clone)]
struct Launcher {
    name: String,
    icon: Icon,
    launch: Launch,
}

fn launcher(name: &str, icon: Icon, launch: Launch) -> Launcher {
    Launcher { name: String::from(name), icon, launch }
}

/// The pinned apps, in the dock and at the top of Start.
fn pinned() -> [Launcher; 11] {
    [
        launcher("Files", Icon::Files, Launch::App(Kind::Files)),
        launcher("Terminal", Icon::Terminal, Launch::App(Kind::Terminal)),
        launcher("Browser", Icon::Browser, Launch::Window("browser")),
        launcher("Notes", Icon::Notes, Launch::Window("notes")),
        launcher("Photos", Icon::Photos, Launch::Window("photos")),
        launcher("Calculator", Icon::Calculator, Launch::Window("calculator")),
        launcher("Task Manager", Icon::Monitor, Launch::App(Kind::Monitor)),
        launcher("Paint", Icon::Paint, Launch::Window("paint")),
        launcher("Bounce", Icon::Bounce, Launch::Window("bounce")),
        launcher("Settings", Icon::Settings, Launch::Window("settings")),
        launcher("About Genesis", Icon::About, Launch::App(Kind::About)),
    ]
}

/// Apps with windows of their own that aren't pinned: in Start and search
/// with the pinned ones, rather than among the terminal's programs.
fn other_apps() -> [Launcher; 4] {
    [
        launcher("Code", Icon::Code, Launch::Window("code")),
        launcher("Music", Icon::Music, Launch::Window("music")),
        launcher("PDF", Icon::Pdf, Launch::Window("pdf")),
        launcher("Video", Icon::Video, Launch::Window("video")),
    ]
}

/// sin of `degrees`, times 1024 (Bhaskara's approximation, within 0.2%).
fn sin(degrees: i32) -> i32 {
    let d = degrees.rem_euclid(360);
    let (d, sign) = if d < 180 { (d, 1) } else { (d - 180, -1) };
    let p = d * (180 - d);
    sign * 4096 * p / (40500 - p)
}

fn cos(degrees: i32) -> i32 {
    sin(degrees + 90)
}

/// The day of the week, 0 for Sunday (Sakamoto's method).
fn weekday(year: i32, month: i32, day: i32) -> usize {
    const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let year = if month < 3 { year - 1 } else { year };
    (year + year / 4 - year / 100 + year / 400 + OFFSETS[(month - 1).clamp(0, 11) as usize] + day).rem_euclid(7) as usize
}

/// A window's buttons, left to right.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TitleButton {
    Minimize,
    Maximize,
    Close,
}

const TITLE_BUTTONS: [TitleButton; 3] = [TitleButton::Minimize, TitleButton::Maximize, TitleButton::Close];

/// What a held-down mouse button is doing.
#[derive(Clone, Copy)]
enum Drag {
    /// Moving the front window, grabbed at this point of its title bar.
    Move { grab_x: i32, grab_y: i32 },
    /// Resizing the front window by some of its edges (`edge`'s bits),
    /// from where the mouse was pressed and how the window was then (its
    /// top left, and its content's size): how it will be on release.
    Resize { edges: u32, from: (i32, i32), start: (i32, i32, usize, usize), to: (i32, i32, usize, usize) },
    /// Pressed inside window `id`'s content: it follows the mouse until
    /// the button comes up.
    Content { id: usize },
    /// Dragging the volume slider in the island.
    Volume,
    /// Dragging a slider in Control Center.
    Panel(popup::Slider),
    /// Carrying a file or folder (see `carry`).
    Carry,
}

struct Window {
    /// Stays the same while the window lives.
    id: usize,
    title: String,
    kind: Option<Kind>,
    icon: Icon,
    x: i32,
    y: i32,
    content: Surface,
    app: Box<dyn App>,
    resizable: bool,
    /// Its program draws its title bar and edges: the desktop draws only
    /// the shadow and rounds the corners.
    frameless: bool,
    minimized: bool,
    /// Filling the screen, or half of it.
    snap: Option<Snap>,
    /// Where and how big the window was before it was snapped or maximized.
    restore: Option<(i32, i32, usize, usize)>,
    /// Fading and growing in, from 0 to 1000.
    appear: Spring,
    /// Moving from somewhere else (when it snaps, or comes back from the
    /// dock): where from, and how far it's got (0 to 1000).
    morph: Option<(Rect, Spring)>,
    /// How the window looked when it started moving, while it moves.
    snapshot: Option<Surface>,
}

/// Where a window can be snapped: half the screen, a quarter, a third, or
/// all of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Snap {
    Left,
    Right,
    Full,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    LeftThird,
    MiddleThird,
    RightThird,
}

type Rect = (i32, i32, i32, i32);

fn inside((x, y, w, h): Rect, px: i32, py: i32) -> bool {
    (x..x + w).contains(&px) && (y..y + h).contains(&py)
}

fn overlap((ax, ay, aw, ah): Rect, (bx, by, bw, bh): Rect) -> bool {
    ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
}

/// The smallest rectangle holding both.
fn union((ax, ay, aw, ah): Rect, (bx, by, bw, bh): Rect) -> Rect {
    if aw <= 0 || ah <= 0 {
        return (bx, by, bw, bh);
    }
    if bw <= 0 || bh <= 0 {
        return (ax, ay, aw, ah);
    }
    let (left, top) = (ax.min(bx), ay.min(by));
    let (right, bottom) = ((ax + aw).max(bx + bw), (ay + ah).max(by + bh));
    (left, top, right - left, bottom - top)
}

/// Whether one of `windows` hides all of `part` of the screen.
fn hidden_by(windows: &[Window], part: Rect) -> bool {
    windows.iter().any(|w| w.solid().is_some_and(|solid| contains(solid, part)))
}

/// Whether `outer` takes in all of `inner`.
fn contains((ox, oy, ow, oh): Rect, (ix, iy, iw, ih): Rect) -> bool {
    iw > 0 && ih > 0 && ox <= ix && oy <= iy && ix + iw <= ox + ow && iy + ih <= oy + oh
}

/// Where two rectangles overlap (nothing if they don't).
fn intersect((ax, ay, aw, ah): Rect, (bx, by, bw, bh): Rect) -> Rect {
    let (left, top) = (ax.max(bx), ay.max(by));
    let (right, bottom) = ((ax + aw).min(bx + bw), (ay + ah).min(by + bh));
    (left, top, (right - left).max(0), (bottom - top).max(0))
}

fn grow((x, y, w, h): Rect, by: i32) -> Rect {
    (x - by, y - by, w + 2 * by, h + 2 * by)
}

/// `amount` (0-1000) of the way from rectangle `a` to `b`.
fn lerp_rect(a: Rect, b: Rect, amount: i32) -> Rect {
    (lerp(a.0, b.0, amount), lerp(a.1, b.1, amount), lerp(a.2, b.2, amount), lerp(a.3, b.3, amount))
}

impl Window {
    /// How tall its title bar is, and how wide its edges (none for a
    /// window whose program draws its own).
    fn top(&self) -> i32 {
        if self.frameless { 0 } else { TITLE_HEIGHT }
    }

    fn side(&self) -> i32 {
        if self.frameless { 0 } else { 1 }
    }

    fn width(&self) -> i32 {
        self.content.width as i32 + 2 * self.side()
    }

    fn height(&self) -> i32 {
        self.content.height as i32 + self.top() + self.side()
    }

    /// The whole window, title bar and edges included, with its top left
    /// at (x, y) and content `width` by `height`.
    fn frame_for(&self, (x, y, width, height): (i32, i32, usize, usize)) -> Rect {
        (x, y, width as i32 + 2 * self.side(), height as i32 + self.top() + self.side())
    }

    /// Where the desktop has it, for its program.
    fn placed(&self) -> Placed {
        let tiled = match self.snap {
            None | Some(Snap::Full) => 0,
            Some(Snap::Left | Snap::LeftThird) => edge::LEFT | edge::TOP | edge::BOTTOM,
            Some(Snap::Right | Snap::RightThird) => edge::RIGHT | edge::TOP | edge::BOTTOM,
            Some(Snap::MiddleThird) => edge::TOP | edge::BOTTOM,
            Some(Snap::TopLeft) => edge::TOP | edge::LEFT,
            Some(Snap::TopRight) => edge::TOP | edge::RIGHT,
            Some(Snap::BottomLeft) => edge::BOTTOM | edge::LEFT,
            Some(Snap::BottomRight) => edge::BOTTOM | edge::RIGHT,
        };
        Placed { maximized: self.maximized(), tiled }
    }

    fn rect(&self) -> Rect {
        (self.x, self.y, self.width(), self.height())
    }

    fn contains(&self, x: i32, y: i32) -> bool {
        !self.minimized && inside(self.rect(), x, y)
    }

    fn maximized(&self) -> bool {
        self.snap == Some(Snap::Full)
    }

    /// Snapped or maximized: lined up with the screen's edges, so drawn
    /// with square corners and no shadow.
    fn tiled(&self) -> bool {
        self.snap.is_some()
    }

    fn radius(&self) -> i32 {
        if self.tiled() { 0 } else { WINDOW_RADIUS }
    }

    /// Where one of the window's buttons is.
    fn title_button(&self, button: TitleButton) -> Rect {
        let index = TITLE_BUTTONS.iter().position(|&b| b == button).unwrap_or(0) as i32;
        let (x, y, _, h) = self.controls();
        (x + index * CONTROL_W, y, CONTROL_W, h)
    }

    /// The capsule holding the window's buttons (nowhere, if it has none).
    fn controls(&self) -> Rect {
        if self.frameless {
            return (self.x, self.y, 0, 0);
        }
        controls_at((self.x, self.y), self.width())
    }

    /// The button under (x, y). A window that can't change size has a
    /// grey maximize button that does nothing.
    fn title_button_at(&self, x: i32, y: i32) -> Option<TitleButton> {
        TITLE_BUTTONS
            .iter()
            .copied()
            .filter(|&b| !self.frameless && (b != TitleButton::Maximize || self.resizable))
            .find(|&button| inside(self.title_button(button), x, y))
    }

    /// The corner it's resized by (none on a window whose program draws
    /// its own edges: it asks to be resized by them).
    fn grip(&self) -> Rect {
        if self.frameless {
            return (self.x, self.y, 0, 0);
        }
        (self.x + self.width() - GRIP, self.y + self.height() - GRIP, GRIP, GRIP)
    }

    /// The window with its shadow: everything drawing it touches.
    fn halo(&self) -> Rect {
        grow(self.rect(), HALO)
    }

    /// Everything drawing it touches, including while it moves.
    fn reach(&self) -> Rect {
        match &self.morph {
            Some((from, _)) => union(self.halo(), grow(*from, HALO)),
            None => self.halo(),
        }
    }

    fn title_bar(&self) -> Rect {
        (self.x, self.y, self.width(), self.top())
    }

    /// Where the app's picture is.
    fn content_rect(&self) -> Rect {
        (self.x + self.side(), self.y + self.top(), self.content.width as i32, self.content.height as i32)
    }

    /// Where screen point (x, y) falls in the window's content.
    fn content_point(&self, x: i32, y: i32) -> (i32, i32) {
        (x - self.x - self.side(), y - self.y - self.top())
    }

    fn content_contains(&self, x: i32, y: i32) -> bool {
        let (cx, cy) = self.content_point(x, y);
        !self.minimized && (0..self.content.width as i32).contains(&cx) && (0..self.content.height as i32).contains(&cy)
    }

    /// Gives the window's content a new size and lets the app redraw (it
    /// hears where the window is first).
    fn resize(&mut self, width: usize, height: usize) {
        self.content = Surface::new(width, height);
        self.app.placed(self.placed());
        self.app.resized(width, height);
        self.app.paint(&mut self.content);
    }

    /// Tells the app its size and place again, as they are (a program
    /// asking to be maximized when it is still needs an answer).
    fn reconfigure(&mut self) {
        self.app.placed(self.placed());
        self.app.resized(self.content.width, self.content.height);
        self.app.paint(&mut self.content);
    }

    /// The part of the screen the window certainly covers, hiding what's
    /// behind: inside its rounded corners. None while it fades or moves
    /// (it's partly see-through then) or is minimized.
    fn solid(&self) -> Option<Rect> {
        if self.minimized || self.animating() {
            return None;
        }
        let r = self.radius();
        let (x, y, w, h) = self.rect();
        Some((x + r, y + r, w - 2 * r, h - 2 * r))
    }

    /// Still growing in or moving.
    fn animating(&self) -> bool {
        self.appear.moving() || self.morph.is_some()
    }

    /// Where it's drawn now, and how solid: while it moves, somewhere
    /// between where it was and where it's going, a little smaller as it
    /// fades in.
    fn drawn(&self) -> (Rect, u8) {
        let mut rect = self.rect();
        if let Some((from, progress)) = &self.morph {
            rect = lerp_rect(*from, rect, progress.get().clamp(-100, 1100));
        }
        let appear = self.appear.get().clamp(0, 1000);
        if appear < 1000 {
            // From 94% of its size, growing about its centre.
            let scale = 940 + appear * 60 / 1000;
            let (w, h) = (rect.2 * scale / 1000, rect.3 * scale / 1000);
            rect = (rect.0 + (rect.2 - w) / 2, rect.1 + (rect.3 - h) / 2, w, h);
        }
        (rect, (appear * 255 / 1000) as u8)
    }
}

/// A window that has gone, still shrinking away (closed) or flying into
/// the dock (minimized).
struct Ghost {
    picture: Surface,
    from: Rect,
    to: Rect,
    progress: Spring,
    radius: i32,
    focused: bool,
}

impl Ghost {
    fn drawn(&self) -> (Rect, u8) {
        let p = self.progress.get().clamp(0, 1000);
        (lerp_rect(self.from, self.to, p), (255 - p * 255 / 1000) as u8)
    }

    fn reach(&self) -> Rect {
        union(grow(self.from, HALO), grow(self.to, HALO))
    }
}

/// Restarting, or turning the computer off.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Power {
    Restart,
    ShutDown,
}

impl Power {
    /// Asking to be sure, after the first click.
    fn confirm(self) -> &'static str {
        match self {
            Power::Restart => "Restart now?",
            Power::ShutDown => "Shut down now?",
        }
    }

    fn progress(self) -> &'static str {
        match self {
            Power::Restart => "Restarting",
            Power::ShutDown => "Shutting down",
        }
    }

    fn now(self) -> ! {
        match self {
            Power::Restart => power::restart(),
            Power::ShutDown => power::shut_down(),
        }
    }
}

pub struct Desktop {
    /// Where frames go: the screen itself, or while the GPU shows them
    /// (`by_gpu`) a picture in memory.
    screen: Surface,
    by_gpu: Option<Frames>,
    /// The frame being drawn.
    frame: Surface,
    /// Where the frame under the pointer gets the pointer drawn on it
    /// before going to the screen (see `present`): just big enough for it.
    pointer_patch: Surface,
    wallpaper: Surface,
    /// The wallpaper blurred and covered by the title bar colour, for the
    /// title bar of the window in front.
    glass: Surface,
    /// The wallpaper blurred, while the lock screen, Task View or shutting
    /// down shows it (made then, and let go after: see
    /// `wallpaper::backdrop`).
    backdrop: Option<Surface>,
    /// What those show; the look being drawn (in the background) to show
    /// next; and the fade from the last look to this one.
    look: Look,
    waiting: Option<(Scene, Appearance, Accent)>,
    fade: Option<Fade>,
    width: i32,
    height: i32,
    /// Back to front: the last window that isn't minimized has the focus.
    windows: Vec<Window>,
    /// The window last told it's in front, and the one the mouse was last
    /// over (their ids).
    told_focus: Option<usize>,
    pointer_in: Option<usize>,
    /// Keys down that a window was told of: the key (its Linux code), the
    /// window's id, and what the key typed, for when it comes up.
    held: Vec<(u16, usize, Option<u8>)>,
    /// Windows that have gone, while they shrink away.
    ghosts: Vec<Ghost>,
    next_id: usize,
    cursor: (i32, i32),
    buttons: u8,
    dragging: Option<Drag>,
    /// The file or folder being dragged, while it is.
    carried: Option<carry::Carried>,
    /// When the last key or mouse movement came (in ticks); if the screen
    /// was dimmed since, the brightness to go back to, and when it was; and
    /// whether it's off by now (nothing's drawn then).
    last_input: u64,
    dimmed: Option<(u8, u64)>,
    dark: bool,
    /// The window whose title bar was clicked last, and when.
    last_title_click: Option<(usize, u64)>,
    start: Start,
    island: Island,
    dock: Dock,
    /// Programs on the boot drive that print rather than open a window.
    console_programs: Vec<String>,
    /// The parts of the screen that have changed and must be drawn again:
    /// a few separate rectangles, so a clock and a cursor far apart don't
    /// make everything between them be drawn too.
    damage: Vec<Rect>,
    /// Only the pointer moved since the screen was last updated.
    cursor_moved: bool,
    /// Where the pointer is drawn on the screen.
    drawn_cursor: (i32, i32),
    /// What was under the pointer when the frame was drawn (`hover_key`),
    /// and the part of the screen its highlight is in.
    hover: u64,
    hover_area: Rect,
    clock: String,
    date: String,
    long_date: String,
    next_second: u64,
    /// The settings in effect.
    settings: Settings,
    /// What's left over when the pointer's speed scales a mouse step, so
    /// slow movements still add up.
    pointer_rest: (i32, i32),
    /// Where the window being dragged will snap if let go now.
    snap_preview: Option<Snap>,
    /// The windows Windows key + D minimized, to bring back.
    hidden_for_desktop: Vec<usize>,
    /// The lock screen, while it's up.
    lock: Option<Lock>,
    /// Restarting or shutting down once every window has closed, and the
    /// first window id opened since (those are asked to close too).
    powering: Option<(Power, usize)>,
    /// The account's name, for Start and the welcome.
    user: String,
    /// What the network and drives looked like a second ago, to say when
    /// they change.
    network: Option<(bool, net::Ip)>,
    drives: Option<Vec<String>>,
    /// Someone has signed in since Genesis started.
    signed_in: bool,
    /// On a laptop, the battery as last read.
    battery: Option<crate::laptop::Battery>,
    /// How low the battery was when last warned of (a percentage; 0 for
    /// not since it was last plugged in).
    battery_warned: u8,
    /// The popup open (Control Center, notifications, search, a menu or
    /// snap layouts), if any, and Task View.
    popup: Option<popup::Popup>,
    overview: Option<overview::Overview>,
    /// The desktop's icons.
    shelf: Shelf,
    /// What the island has said, newest first, for the notification center.
    past: Vec<popup::Past>,
    /// News waits in the notification center instead of the island.
    do_not_disturb: bool,
    /// The window whose green button the pointer rests on, and since when.
    layout_hover: Option<(usize, u64)>,
    /// Programs asked to open, until their window appears: their icon,
    /// name, and when (in cycles), to say how long they took (`frames`).
    opening: Vec<(Icon, String, u64)>,
    /// Counts changes of wallpaper or colours, so pictures made from them
    /// (the shelf's glass) know when they're out of date.
    scenery_changes: u64,
}

impl Desktop {
    /// Sets up the desktop, with the terminal and Task Manager open.
    pub fn new() -> Desktop {
        // Typing goes to the desktop from now on, so nothing typed before
        // the lock screen appears can reach the shell.
        // Anything typed while Genesis was starting is dropped too.
        keyboard::send_to_desktop(true);
        keyboard::discard_terminal_keys();
        let screen = console::screen_surface();
        let (width, height) = (screen.width as i32, screen.height as i32);
        settings::load();
        let settings = settings::current();
        theme::set(settings.appearance, settings.accent);
        crate::audio::set_volume(settings.volume);
        crate::audio::set_system_sounds(settings.sounds);
        net::with(|net| net.firewall.answer_pings = settings.answer_pings);
        crate::energy::update_saver();
        let Scenery { look, wallpaper, glass } = Scenery::render(settings.wallpaper, settings.appearance, settings.accent, screen.width, screen.height);

        let apps: Vec<Launcher> = pinned().into_iter().chain(other_apps()).collect();
        let mut console_programs: Vec<String> = process::programs()
            .iter()
            .map(|p| p.name().to_string())
            .filter(|name| !apps.iter().any(|l| matches!(l.launch, Launch::Window(app) if app == name)))
            .collect();
        console_programs.sort();

        let lock = Lock::at_start();
        let mut desktop = Desktop {
            frame: Surface::new(screen.width, screen.height),
            pointer_patch: Surface::new((2 * CURSOR_REACH + 20) as usize, (2 * CURSOR_REACH + 20) as usize),
            screen,
            by_gpu: None,
            wallpaper,
            glass,
            backdrop: None,
            look,
            waiting: None,
            fade: None,
            width,
            height,
            windows: Vec::new(),
            told_focus: None,
            held: Vec::new(),
            pointer_in: None,
            ghosts: Vec::new(),
            next_id: 0,
            cursor: (width / 2, height / 2),
            buttons: 0,
            dragging: None,
            carried: None,
            last_input: 0,
            dimmed: None,
            dark: false,
            last_title_click: None,
            start: Start::new(),
            island: Island::new(),
            dock: Dock::new(),
            console_programs,
            damage: alloc::vec![(0, 0, width, height)],
            cursor_moved: false,
            drawn_cursor: (width / 2, height / 2),
            hover: 0,
            hover_area: (0, 0, 0, 0),
            clock: String::new(),
            date: String::new(),
            long_date: String::new(),
            next_second: 0,
            settings,
            pointer_rest: (0, 0),
            powering: None,
            snap_preview: None,
            hidden_for_desktop: Vec::new(),
            user: accounts::load().map_or(String::new(), |account| account.name),
            lock,
            network: None,
            drives: None,
            signed_in: false,
            battery: None,
            battery_warned: 0,
            popup: None,
            overview: None,
            shelf: Shelf::new(),
            past: Vec::new(),
            do_not_disturb: false,
            layout_hover: None,
            scenery_changes: 0,
            opening: Vec::new(),
        };
        desktop.rescan_shelf();
        super::icons::prepare();
        desktop.open(Kind::Monitor);
        desktop.open(Kind::Terminal);
        if desktop.lock.is_none() {
            desktop.welcome();
        }
        desktop
    }

    /// The window in front, which gets the keyboard.
    fn focused(&self) -> Option<usize> {
        self.windows.iter().rposition(|w| !w.minimized)
    }

    /// Marks part of the screen to be drawn again.
    fn damage(&mut self, rect: Rect) {
        if rect.2 > 0 && rect.3 > 0 {
            add_damage(&mut self.damage, rect);
        }
    }

    /// What to draw this frame: the changed areas, each grown to take in
    /// all of any glass it touches and kept on the screen, those that then
    /// touch put together. (Until that settles: putting two together can
    /// reach more glass.)
    fn take_damage(&mut self) -> Vec<Rect> {
        let (w, h) = (self.width, self.height);
        let mut areas = core::mem::take(&mut self.damage);
        for _ in 0..4 {
            let mut next: Vec<Rect> = Vec::new();
            for &area in &areas {
                let area = self.with_glass(area);
                let (x0, y0) = (area.0.max(0), area.1.max(0));
                let area = (x0, y0, (area.0 + area.2).min(w) - x0, (area.1 + area.3).min(h) - y0);
                if area.2 > 0 && area.3 > 0 {
                    add_damage(&mut next, area);
                }
            }
            let settled = next.len() == areas.len() && next.iter().all(|a| areas.contains(a));
            areas = next;
            if settled {
                break;
            }
        }
        areas
    }

    fn damage_all(&mut self) {
        self.damage((0, 0, self.width, self.height));
    }

    /// A window, with its shadow.
    fn damage_window(&mut self, index: usize) {
        let reach = self.windows[index].reach();
        self.damage(reach);
    }

    /// The parts of the screen that are frosted glass: what's behind them
    /// shows through, blurred, so when anything behind changes, all of the
    /// glass must be drawn again.
    fn glass_areas(&self) -> [Rect; 5] {
        let start = if self.start.visible() { self.start_panel_drawn() } else { (0, 0, 0, 0) };
        let [left, right] = self.bar_capsules();
        [left, right, self.dock_plate(), start, self.popup_drawn().unwrap_or((0, 0, 0, 0))]
    }

    /// Grows `area` to take in all of any glass it touches.
    fn with_glass(&self, mut area: Rect) -> Rect {
        for _ in 0..3 {
            for glass in self.glass_areas() {
                if glass.2 > 0 && overlap(glass, area) {
                    area = union(area, glass);
                }
            }
        }
        area
    }

    /// The part of the screen windows go in: below the menu bar, above the
    /// dock.
    fn work_area(&self) -> Rect {
        let bottom = self.height - DOCK_HEIGHT - DOCK_MARGIN - 6;
        (0, WORK_TOP, self.width, bottom - WORK_TOP)
    }

    /// Opens an app, or brings forward the window it already has if only
    /// one of it may be open.
    fn open(&mut self, kind: Kind) {
        if kind == Kind::Terminal
            && let Some(index) = self.windows.iter().position(|w| w.kind == Some(kind))
        {
            self.unminimize(index);
            return;
        }
        let asked = crate::cpu::cycles();
        let new_window = apps::create(kind);
        let name = new_window.title.clone();
        self.add(new_window);
        profile::opened(&name, crate::cpu::cycles().wrapping_sub(asked));
    }

    fn add(&mut self, new_window: NewWindow) {
        let NewWindow { title, width, height, mut app, kind, icon } = new_window;
        let (_, top, _, work_height) = self.work_area();
        // The terminal starts on the left, Task Manager on the right, and
        // everything else cascades from the top left.
        let (x, y) = match kind {
            Some(Kind::Terminal) => (40, top + 22),
            // (Beside the desktop icons, which run down the right edge.)
            Some(Kind::Monitor) => (self.width - width as i32 - 40 - 112, top + 22),
            _ => {
                let step = 30 * (self.windows.len() as i32 % 8);
                (140 + step, top + 60 + step)
            }
        };
        // Keep as much of the window on screen as possible (a program
        // drawing its own title bar has none of Genesis's).
        let frameless = app.frameless();
        let (title_height, side) = if frameless { (0, 0) } else { (TITLE_HEIGHT, 1) };
        let x = x.min(self.width - width as i32 - 2 * side).max(0);
        let y = y.min(top + work_height - title_height - height as i32 - side).max(top);
        let mut content = Surface::new(width, height);
        app.paint(&mut content);
        let id = self.next_id;
        self.next_id += 1;
        let resizable = app.resizable();
        // The island stops saying the app is opening.
        self.island.window_opened(icon);
        if let Some(at) = self.opening.iter().position(|(i, ..)| *i == icon) {
            let (_, name, asked) = self.opening.swap_remove(at);
            profile::opened(&name, crate::cpu::cycles().wrapping_sub(asked));
        }
        self.windows.push(Window {
            id,
            title,
            kind,
            icon,
            x,
            y,
            content,
            app,
            resizable,
            frameless,
            minimized: false,
            snap: None,
            restore: None,
            appear: Spring::new(0, anim::SMOOTH),
            morph: None,
            snapshot: None,
        });
        self.windows.last_mut().unwrap().appear.set(1000);
        // The window that was in front loses its focus.
        if let Some(previous) = self.windows.len().checked_sub(2) {
            self.damage_window(previous);
        }
        self.damage_window(self.windows.len() - 1);
        self.damage(self.bar_reach());
    }

    /// Starts an app.
    fn launch(&mut self, launch: &Launch) {
        self.dock_hop(launch);
        match launch {
            Launch::App(kind) => self.open(*kind),
            Launch::Window(name) => {
                // Programs take a moment to open their window: the island
                // says it's coming.
                let asked = crate::cpu::cycles();
                if start_program(name) {
                    let label = pinned().into_iter().chain(other_apps()).find(|l| l.launch == *launch).map_or(String::from(*name), |l| l.name);
                    let icon = Icon::for_program(name);
                    self.notify(Notice::opening(icon, format!("Opening {label}")), 8000);
                    self.opening.retain(|(i, ..)| *i != icon);
                    self.opening.push((icon, label, asked));
                }
            }
            Launch::Console(name) => {
                // Its output appears in the terminal, so show that.
                start_program(name);
                self.open(Kind::Terminal);
            }
        }
    }

    /// Puts the windows programs opened on screen, in front.
    fn adopt_new_windows(&mut self) {
        for new_window in client::take_new() {
            self.cancel_carry();
            self.dragging = None;
            self.add(new_window);
        }
    }

    /// Moves window `index` to the front.
    fn focus(&mut self, index: usize) {
        if let Some(previous) = self.focused() {
            self.damage_window(previous);
        }
        let window = self.windows.remove(index);
        self.windows.push(window);
        self.damage_window(self.windows.len() - 1);
        self.damage(self.bar_reach());
    }

    /// Brings back window `index` if it's minimized (out of the dock), and
    /// moves it to the front.
    fn unminimize(&mut self, index: usize) {
        if self.windows[index].minimized {
            let from = self.dock_icon_for(index);
            let window = &mut self.windows[index];
            window.minimized = false;
            window.app.restored();
            if let Some(from) = from {
                let mut progress = Spring::new(0, anim::SNAPPY);
                progress.set(1000);
                window.morph = Some((from, progress));
            }
            window.appear.jump(0);
            window.appear.set(1000);
        }
        self.focus(index);
    }

    /// Takes window `index` off the screen, leaving a picture of it to
    /// shrink away (or fly to `to`).
    fn leave_ghost(&mut self, index: usize, to: Option<Rect>, feel: anim::Feel) {
        let focused = self.focused() == Some(index);
        let window = &self.windows[index];
        let (rect, _) = window.drawn();
        let picture = render_window(&self.glass, window, focused);
        let to = to.unwrap_or_else(|| {
            // Closing: shrinks a little as it fades.
            let (w, h) = (rect.2 * 92 / 100, rect.3 * 92 / 100);
            (rect.0 + (rect.2 - w) / 2, rect.1 + (rect.3 - h) / 2, w, h)
        });
        let mut progress = Spring::new(0, feel);
        progress.set(1000);
        let ghost = Ghost { picture, from: rect, to, progress, radius: window.radius(), focused };
        self.damage(ghost.reach());
        self.ghosts.push(ghost);
    }

    /// What the close button does: asks the app, and takes the window away
    /// if it agrees.
    fn close_window(&mut self, index: usize) {
        if self.windows[index].app.close() {
            self.leave_ghost(index, None, anim::SMOOTH);
            self.damage_window(index);
            self.windows.remove(index);
            if let Some(next) = self.focused() {
                self.damage_window(next);
            }
            self.damage(self.bar_reach());
        }
    }

    /// Minimizes window `index` into the dock; the next one comes to the
    /// front.
    fn minimize(&mut self, index: usize) {
        let target = self.dock_icon_for(index);
        self.leave_ghost(index, target, anim::SNAPPY);
        self.damage_window(index);
        self.windows[index].minimized = true;
        if let Some(next) = self.focused() {
            self.damage_window(next);
        }
        self.damage(self.bar_reach());
    }

    /// Sends typing to the terminal when it's in front, otherwise to us.
    fn route_keyboard(&self) {
        let terminal_in_front = self.focused().is_some_and(|i| self.windows[i].kind == Some(Kind::Terminal));
        let ours = self.lock.is_some() || self.start.open || self.popup_open() || self.overview_open() || self.carried.is_some();
        keyboard::send_to_desktop(ours || !terminal_in_front);
        // Hindi and Punjabi letters only go to programs, which can show them.
        keyboard::wants_text(!ours && self.focused().is_some_and(|i| self.windows[i].app.is_program()));
    }

    /// The next keyboard layout (Win+Space, or the menu bar's label): says
    /// which in the island.
    fn switch_layout(&mut self) {
        let layout = keyboard::next_layout();
        let detail = match layout {
            keyboard::Layout::English => String::from("Win+Space switches"),
            _ => String::from("In apps; Win+Space switches"),
        };
        self.notify(Notice::new(island::Badge::Symbol(Symbol::Search), format!("Typing in {}", layout.name()), detail), 1500);
        self.damage(self.bar_reach());
    }

    /// Locks the computer (Win+L, or Lock in Control Center).
    fn lock_now(&mut self) {
        if self.start.open {
            self.open_start(false);
        }
        if self.popup.is_some() {
            self.damage(self.popup_reach());
            self.popup = None;
        }
        if self.overview.is_some() {
            self.overview = None;
        }
        self.cancel_carry();
        self.dragging = None;
        self.show_snap_preview(None);
        self.lock = Lock::now();
        if self.lock.is_some() {
            // The desktop blurs away into the lock screen.
            self.fade_from_screen(LOCK_FADE_MS);
        }
        self.damage_all();
    }

    /// Carries out what an app asked for.
    fn apply(&mut self, index: usize, action: Action) {
        match action {
            Action::Nothing => {}
            Action::Repaint => {
                let window = &mut self.windows[index];
                window.app.paint(&mut window.content);
                let content = window.content_rect();
                self.damage(content);
            }
            Action::Open(new_window) => self.add(new_window),
            Action::Carry(path) => self.start_carry(path),
        }
    }

    fn toggle_maximize(&mut self, index: usize) {
        let full = self.windows[index].maximized();
        self.snap(index, if full { None } else { Some(Snap::Full) });
    }

    /// The whole of a window snapped to `snap`, title bar included.
    fn snap_frame(&self, snap: Snap) -> Rect {
        let (_, top, width, height) = self.work_area();
        let (half, middle) = (width / 2, top + height / 2);
        let (third, two_thirds) = (width / 3, width * 2 / 3);
        match snap {
            Snap::Full => (0, top, width, height),
            Snap::Left => (0, top, half, height),
            Snap::Right => (half, top, width - half, height),
            Snap::TopLeft => (0, top, half, middle - top),
            Snap::TopRight => (half, top, width - half, middle - top),
            Snap::BottomLeft => (0, middle, half, top + height - middle),
            Snap::BottomRight => (half, middle, width - half, top + height - middle),
            Snap::LeftThird => (0, top, third, height),
            Snap::MiddleThird => (third, top, two_thirds - third, height),
            Snap::RightThird => (two_thirds, top, width - two_thirds, height),
        }
    }

    /// Snaps window `index` to half the screen or all of it, or with `None`
    /// puts it back where it was before. It slides there.
    fn snap(&mut self, index: usize, snap: Option<Snap>) {
        if !self.windows[index].resizable {
            return;
        }
        let frame = snap.map(|snap| self.snap_frame(snap));
        self.damage_window(index);
        let window = &mut self.windows[index];
        let before = window.drawn().0;
        match frame {
            None => {
                window.snap = None;
                if let Some((x, y, width, height)) = window.restore.take() {
                    (window.x, window.y) = (x, y);
                    window.resize(width, height);
                }
            }
            Some((x, y, w, h)) => {
                if window.restore.is_none() {
                    window.restore = Some((window.x, window.y, window.content.width, window.content.height));
                }
                window.snap = snap;
                // An app that can't be that narrow sticks out past the edge.
                let (min_width, min_height) = window.app.min_size();
                let width = ((w - 2 * window.side()).max(1) as usize).max(min_width);
                let height = ((h - window.top() - window.side()).max(1) as usize).max(min_height);
                (window.x, window.y) = (x, y);
                window.resize(width, height);
            }
        }
        let mut progress = Spring::new(0, anim::SNAPPY);
        progress.set(1000);
        window.morph = Some((before, progress));
        window.snapshot = None;
        self.damage_window(index);
    }

    /// Where a window dragged with the pointer at (x, y) would snap: into a
    /// quarter in a corner, to a side against the left or right edge, or
    /// full screen at the top.
    fn snap_target(&self, x: i32, y: i32) -> Option<Snap> {
        const CORNER: i32 = 80;
        let (left, right) = (x <= 0, x >= self.width - 1);
        let (high, low) = (y <= WORK_TOP + CORNER, y >= self.height - CORNER);
        match () {
            _ if left && high => Some(Snap::TopLeft),
            _ if left && low => Some(Snap::BottomLeft),
            _ if right && high => Some(Snap::TopRight),
            _ if right && low => Some(Snap::BottomRight),
            _ if left => Some(Snap::Left),
            _ if right => Some(Snap::Right),
            _ if y <= 0 => Some(Snap::Full),
            _ => None,
        }
    }

    /// Shows or hides where the dragged window will snap.
    fn show_snap_preview(&mut self, preview: Option<Snap>) {
        if preview != self.snap_preview {
            for snap in [self.snap_preview, preview].into_iter().flatten() {
                self.damage(self.snap_frame(snap));
            }
            self.snap_preview = preview;
        }
    }

    /// Windows key + D: minimizes every window, or brings back the ones it
    /// minimized.
    fn show_desktop(&mut self) {
        if self.windows.iter().any(|w| !w.minimized) {
            self.hidden_for_desktop = self.windows.iter().filter(|w| !w.minimized).map(|w| w.id).collect();
            for index in (0..self.windows.len()).rev() {
                if !self.windows[index].minimized {
                    self.minimize(index);
                }
            }
        } else {
            let hidden = core::mem::take(&mut self.hidden_for_desktop);
            for id in hidden {
                if let Some(index) = self.windows.iter().position(|w| w.id == id) {
                    self.unminimize(index);
                }
            }
        }
        self.damage_all();
    }

    /// The Windows key shortcuts.
    fn shortcut(&mut self, key: u8) {
        if key == keyboard::WIN_E {
            return self.open(Kind::Files);
        }
        if key == keyboard::WIN_D {
            return self.show_desktop();
        }
        let Some(index) = self.focused() else { return };
        let snap = self.windows[index].snap;
        match key {
            keyboard::WIN_LEFT if snap == Some(Snap::Right) => self.snap(index, None),
            keyboard::WIN_LEFT => self.snap(index, Some(Snap::Left)),
            keyboard::WIN_RIGHT if snap == Some(Snap::Left) => self.snap(index, None),
            keyboard::WIN_RIGHT => self.snap(index, Some(Snap::Right)),
            keyboard::WIN_UP => self.snap(index, Some(Snap::Full)),
            keyboard::WIN_DOWN if snap.is_some() => self.snap(index, None),
            keyboard::WIN_DOWN => self.minimize(index),
            _ => {}
        }
    }

    /// Starts restarting or shutting down: every window is asked to close,
    /// and once they all have, the power goes. Programs with unsaved work
    /// can ask about it first; meanwhile the island says what it's
    /// waiting for, with buttons to cancel or go ahead anyway.
    fn start_power(&mut self, power: Power) {
        self.open_start(false);
        self.powering = Some((power, self.next_id));
        self.cancel_carry();
        self.dragging = None;
        for index in (0..self.windows.len()).rev() {
            if self.windows[index].app.close() {
                self.leave_ghost(index, None, anim::SMOOTH);
                self.windows.remove(index);
            }
        }
        self.damage_all();
    }

    /// The last thing on screen before the power goes.
    fn power_now(&mut self, power: Power) -> ! {
        gpu::screen::end(&mut self.by_gpu, &mut self.screen, "the computer is turning off");
        let (cx, cy) = (self.width / 2, self.height / 2);
        let backdrop = self.backdrop.take().unwrap_or_else(|| wallpaper::backdrop(&self.wallpaper));
        let frame = &mut self.frame;
        frame.blit(&backdrop, 0, 0);
        super::icons::draw(frame, Icon::Logo, cx - 36, cy - 84, 72);
        let text = power.progress();
        frame.draw_text(cx - SUBTITLE.width(text) as i32 / 2, cy + 8, text, SUBTITLE, palette().text, None);
        let note = "Saving everything to disk";
        frame.draw_text(cx - UI.width(note) as i32 / 2, cy + 44, note, UI, palette().text_secondary, None);
        self.screen.blit(&self.frame, 0, 0);
        // A moment for programs that just closed their windows to finish.
        scheduler::sleep(600);
        power.now()
    }

    /// From what's on the screen now to whatever is drawn next, fading over
    /// `ms` milliseconds.
    fn fade_from_screen(&mut self, ms: u64) {
        let mut from = Surface::new(self.width as usize, self.height as usize);
        from.blit(&self.frame, 0, 0);
        self.fade = Some(Fade { from, started: interrupts::ticks(), ms });
    }

    /// The lock screen has gone (fading away, the desktop clearing from
    /// behind its blur): says hello.
    fn unlocked(&mut self) {
        self.fade_from_screen(UNLOCK_FADE_MS);
        self.lock = None;
        if self.overview.is_none() {
            self.backdrop = None;
        }
        if self.user.is_empty() {
            self.user = accounts::load().map_or(String::new(), |account| account.name);
        }
        // Signed in: Wi-Fi turns on to join a network it knows, and
        // Bluetooth so its devices come back (once; then they're left as
        // they're set).
        if !self.signed_in {
            self.signed_in = true;
            crate::wifi::signed_in();
            crate::bluetooth::signed_in();
        }
        self.welcome();
        self.damage_all();
    }

    /// A screenshot: the whole screen, or the window in front (as drawn,
    /// without the pointer), saved as a PNG on a thread of its own (see
    /// `screenshot`).
    fn screenshot(&mut self, window_only: bool) {
        let front = self.focused().filter(|_| window_only).map(|i| self.windows[i].rect());
        let rect = front.unwrap_or((0, 0, self.width, self.height));
        let (width, height, pixels) = self.frame.copy_xrgb(rect);
        if width == 0 || height == 0 {
            return;
        }
        if !super::screenshot::save(width, height, pixels) {
            let notice = Notice::new(island::Badge::App(Icon::Picture), String::from("Still saving the last screenshot"), String::new());
            self.notify(notice, 2500);
        }
    }

    fn welcome(&mut self) {
        let text = if self.user.is_empty() { String::from("Welcome to Genesis") } else { format!("Welcome, {}", self.user) };
        self.notify(Notice::new(island::Badge::App(Icon::Logo), text, String::new()), 2600);
    }

    /// Tells window `index` (in front) of key `stroke`, noting it, so the
    /// key coming up goes there too.
    fn stroke_to(&mut self, index: usize, stroke: keyboard::Stroke) {
        let id = self.windows[index].id;
        match stroke.change {
            keyboard::Change::Press => {
                self.held.retain(|&(code, ..)| code != stroke.code);
                self.held.push((stroke.code, id, stroke.key));
            }
            // (Not for a key that went down elsewhere.)
            keyboard::Change::Repeat if !self.held.iter().any(|&(code, window, _)| code == stroke.code && window == id) => return,
            keyboard::Change::Repeat => {}
            keyboard::Change::Release => return,
        }
        self.windows[index].app.stroke(stroke);
    }

    /// Key `stroke` came up: the window told it went down hears (or, if
    /// none was, the window in front hears the modifier keys changed).
    fn key_released(&mut self, stroke: keyboard::Stroke) {
        let Some(at) = self.held.iter().position(|&(code, ..)| code == stroke.code) else {
            if let Some(index) = self.focused() {
                self.windows[index].app.modifiers(stroke.modifiers);
            }
            return;
        };
        let (_, id, key) = self.held.remove(at);
        if let Some(index) = self.windows.iter().position(|w| w.id == id) {
            self.windows[index].app.stroke(keyboard::Stroke { key, ..stroke });
        }
    }

    /// Window `index` is losing the keyboard: the keys it was told went
    /// down come up, for it (with no modifier keys held, as it sees it).
    fn release_held(&mut self, index: usize) {
        let id = self.windows[index].id;
        let time = (interrupts::ticks() * 1000 / interrupts::TIMER_HZ) as u32;
        let modifiers = if keyboard::caps_lock() { keyboard::MOD_CAPS } else { 0 };
        while let Some(at) = self.held.iter().position(|&(_, window, _)| window == id) {
            let (code, _, key) = self.held.remove(at);
            let stroke = keyboard::Stroke { code, change: keyboard::Change::Release, key, modifiers, time };
            self.windows[index].app.stroke(stroke);
        }
    }

    fn handle_keys(&mut self) {
        while let Some(input) = keyboard::next_desktop_input() {
            // (A key that opened Start, say, changes where the next ones go.)
            self.route_keyboard();
            self.input_seen();
            let stroke = match input {
                keyboard::Input::Key(stroke) => stroke,
                keyboard::Input::Text(c) => {
                    // (Start's search and the menus take English letters only.)
                    let ours = self.lock.is_some() || self.start.open || self.popup_open() || self.overview_open();
                    if !ours
                        && let Some(index) = self.focused()
                    {
                        let action = self.windows[index].app.text(c);
                        self.apply(index, action);
                    }
                    continue;
                }
            };
            if stroke.change == keyboard::Change::Release && stroke.code != 0 {
                self.key_released(stroke);
            }
            let Some(key) = stroke.key else {
                // A key that types nothing (Shift, F5): only for programs
                // that follow keys, if the window in front has the keyboard.
                let ours = self.lock.is_some() || self.start.open || self.popup_open() || self.overview_open() || self.carried.is_some();
                if stroke.change == keyboard::Change::Press
                    && stroke.code != 0
                    && !ours
                    && let Some(index) = self.focused()
                {
                    self.stroke_to(index, stroke);
                }
                continue;
            };
            // The volume, brightness and power keys work whatever's in front,
            // even locked.
            match key {
                keyboard::VOLUME_UP | keyboard::VOLUME_DOWN | keyboard::MUTE => {
                    self.volume_key(key);
                    continue;
                }
                keyboard::BRIGHTNESS_UP | keyboard::BRIGHTNESS_DOWN => {
                    self.brightness_key(key == keyboard::BRIGHTNESS_UP);
                    continue;
                }
                keyboard::POWER_BUTTON => {
                    self.power_button();
                    continue;
                }
                _ => {}
            }
            // Locked: every key goes to the lock screen.
            if let Some(lock) = &mut self.lock {
                if lock.key(key) {
                    self.unlocked();
                } else {
                    self.damage_all();
                }
                continue;
            }
            if key == keyboard::WIN_L {
                self.lock_now();
                continue;
            }
            if key == keyboard::ESCAPE && self.carried.is_some() {
                self.cancel_carry();
                continue;
            }
            match key {
                keyboard::WIN_TAB => {
                    self.toggle_overview();
                    continue;
                }
                keyboard::WIN_SPACE => {
                    self.switch_layout();
                    continue;
                }
                keyboard::PRINT_SCREEN | keyboard::PRINT_WINDOW => {
                    self.screenshot(key == keyboard::PRINT_WINDOW);
                    continue;
                }
                keyboard::SEARCH => {
                    if self.overview_open() {
                        self.close_overview(None);
                    }
                    self.open_search();
                    continue;
                }
                keyboard::WIN_A => {
                    self.open_popup(PopupKind::Control);
                    continue;
                }
                keyboard::WIN_N => {
                    self.open_popup(PopupKind::Notifications);
                    continue;
                }
                _ => {}
            }
            if self.overview_open() {
                self.overview_key(key);
                continue;
            }
            if key == keyboard::START {
                if self.popup_open() {
                    self.close_popup();
                }
                self.open_start(!self.start.open);
                continue;
            }
            if self.popup_key(key) {
                continue;
            }
            if (keyboard::WIN_LEFT..=keyboard::WIN_E).contains(&key) {
                if self.start.open {
                    self.open_start(false);
                }
                self.shortcut(key);
                continue;
            }
            if self.start.open {
                self.start_key(key);
                continue;
            }
            if key == keyboard::ALT_F4 {
                if let Some(index) = self.focused() {
                    self.close_window(index);
                }
                continue;
            }
            if key == keyboard::ALT_TAB {
                // Send the front window to the back, so the next comes forward.
                if let Some(index) = self.focused() {
                    let window = self.windows.remove(index);
                    self.windows.insert(0, window);
                    if let Some(front) = self.focused() {
                        let window = &mut self.windows[front];
                        window.appear.jump(600);
                        window.appear.set(1000);
                    }
                }
                self.damage_all();
                continue;
            }
            if let Some(index) = self.focused() {
                if stroke.code != 0 {
                    self.stroke_to(index, stroke);
                }
                let action = self.windows[index].app.key(key);
                self.apply(index, action);
            }
        }
    }

    /// Scales a mouse step by the pointer speed setting.
    fn pointer_step(&mut self, dx: i32, dy: i32) -> (i32, i32) {
        let (times, over) = self.settings.pointer.factor();
        let (rest_x, rest_y) = self.pointer_rest;
        let (x, y) = (dx * times + rest_x, dy * times + rest_y);
        self.pointer_rest = (x.rem_euclid(over), y.rem_euclid(over));
        (x.div_euclid(over), y.div_euclid(over))
    }

    /// Puts changed settings into effect: colours, wallpaper, pointer
    /// speed and clock, and lets every window know.
    fn apply_settings(&mut self) {
        let settings = settings::current();
        theme::set(settings.appearance, settings.accent);
        self.scenery_changes += 1;
        crate::audio::set_volume(settings.volume);
        crate::audio::set_system_sounds(settings.sounds);
        net::with(|net| net.firewall.answer_pings = settings.answer_pings);
        crate::energy::update_saver();
        let scenery = settings.wallpaper != self.settings.wallpaper
            || settings.appearance != self.settings.appearance
            || settings.accent != self.settings.accent;
        if scenery {
            self.change_look(settings.wallpaper, settings.appearance, settings.accent);
        }
        if settings.volume != self.settings.volume {
            let notice = Notice::new(island::Badge::Symbol(volume_symbol(settings.volume)), String::from("Volume"), format!("{}%", settings.volume));
            self.notify(notice.with_meter(settings.volume), 1600);
            self.damage(self.bar_reach());
        }
        // Only a change in how things look means drawing everything again
        // (not, say, the volume); programs hear about every change.
        let look = scenery || settings.clock_24 != self.settings.clock_24;
        if settings.accent != self.settings.accent {
            // The logo takes the accent's colours.
            super::icons::forget();
        }
        for window in &mut self.windows {
            window.app.settings_changed();
            if look {
                window.app.paint(&mut window.content);
                window.snapshot = None;
            }
        }
        self.settings = settings;
        if look {
            // Draw the clock again, in case its style changed.
            (self.clock, self.next_second) = (String::new(), 0);
            self.damage_all();
        }
    }

    /// Shows the wallpaper for these settings: at once if it's drawn
    /// already (the other appearance usually is), or once it's been drawn
    /// in the background.
    fn change_look(&mut self, scene: Scene, appearance: Appearance, accent: Accent) {
        if self.look.fits(scene, appearance, accent) {
            self.waiting = None;
            return;
        }
        self.waiting = Some((scene, appearance, accent));
        // (It may be ready already.)
        self.collect_prepared();
        if self.waiting.is_some() {
            let (w, h) = (self.width as usize, self.height as usize);
            wallpaper::prepare(scene, appearance, accent, w, h);
        }
    }

    /// Takes a scenery drawn in the background, to show if it's the one
    /// waited for (an older one, from a look since changed again, is let go).
    fn collect_prepared(&mut self) {
        let Some(made) = wallpaper::take_prepared() else { return };
        if let Some((scene, appearance, accent)) = self.waiting
            && made.look.fits(scene, appearance, accent)
        {
            self.show_look(made, accent);
        }
    }

    /// Puts `scenery` on the screen, fading from how it looked. The look it
    /// replaces is let go: the other appearance isn't kept ready (it's two
    /// whole screens' worth of memory, for a switch that's rare), so
    /// switching draws it then, on another core, a moment before the fade.
    fn show_look(&mut self, scenery: Scenery, _accent: Accent) {
        self.fade_from_screen(FADE_MS);
        let Scenery { look, wallpaper, glass } = scenery;
        self.look = look;
        self.wallpaper = wallpaper;
        self.glass = glass;
        // Made again from the new wallpaper when next needed.
        self.backdrop = None;
        self.waiting = None;
        self.scenery_changes += 1;
        // Windows' title bars show the glass.
        for window in &mut self.windows {
            window.snapshot = None;
        }
        self.damage_all();
    }

    fn handle_mouse(&mut self) {
        while let Some(event) = mouse::next_event() {
            self.input_seen();
            let (dx, dy) = self.pointer_step(event.dx, event.dy);
            let x = (self.cursor.0 + dx).clamp(0, self.width - 1);
            let y = (self.cursor.1 + dy).clamp(0, self.height - 1);
            if let Some(lock) = &mut self.lock {
                // Locked: only the pointer moves, and clicks go to the lock screen.
                if (x, y) != self.cursor {
                    (self.cursor, self.cursor_moved) = ((x, y), true);
                }
                let pressed = event.buttons & mouse::LEFT_BUTTON != 0 && self.buttons & mouse::LEFT_BUTTON == 0;
                self.buttons = event.buttons;
                if pressed {
                    if lock.click(x, y, self.width, self.height) {
                        self.unlocked();
                    } else {
                        self.damage_all();
                    }
                }
                continue;
            }
            if (x, y) != self.cursor {
                self.cursor = (x, y);
                self.cursor_moved = true;
                self.update_hover();
                self.drag_to(x, y);
                self.hover(x, y);
            }
            if event.wheel != 0 && !self.start.open && self.wheel_volume(x, y, event.wheel) {
                // The wheel over the island or the speaker changed the volume.
            } else if event.wheel != 0
                && !self.start.open
                && let Some(index) = self.windows.iter().rposition(|w| w.contains(x, y))
            {
                // (Already in rows: see `mouse::NOTCH_ROWS`.)
                let action = self.windows[index].app.scroll(event.wheel);
                self.apply(index, action);
            }
            let was_down = self.buttons & mouse::LEFT_BUTTON != 0;
            let down = event.buttons & mouse::LEFT_BUTTON != 0;
            let right_pressed = event.buttons & mouse::RIGHT_BUTTON != 0 && self.buttons & mouse::RIGHT_BUTTON == 0;
            let right_released = event.buttons & mouse::RIGHT_BUTTON == 0 && self.buttons & mouse::RIGHT_BUTTON != 0;
            let middle = (event.buttons ^ self.buttons) & mouse::MIDDLE_BUTTON != 0;
            self.buttons = event.buttons;
            if right_pressed {
                self.right_click(x, y);
            }
            if right_released {
                self.other_button(x, y, Button::Right, false);
            }
            if middle {
                self.other_button(x, y, Button::Middle, event.buttons & mouse::MIDDLE_BUTTON != 0);
            }
            if down && !was_down {
                self.click(x, y);
            }
            if !down && was_down {
                self.release();
            }
        }
    }

    /// Finds what's under the pointer now; if that changed, its old
    /// highlight goes and the new one appears.
    fn update_hover(&mut self) {
        let hover = self.hover_key(self.cursor.0, self.cursor.1);
        if hover != self.hover {
            self.damage(self.hover_area);
            self.hover = hover;
            self.hover_area = self.hover_area(hover);
            self.damage(self.hover_area);
            self.start_hovered(hover);
        }
    }

    /// Whether (x, y) is on the menu bar, the island, the dock or Start,
    /// rather than on a window.
    fn over_shell(&self, x: i32, y: i32) -> bool {
        inside(self.bar_rect(), x, y)
            || inside(self.island_rect(), x, y)
            || inside(self.dock_plate(), x, y)
            || (self.start.visible() && inside(self.start_panel_drawn(), x, y))
    }

    /// Tells the window in front where the mouse is, when it's over its
    /// content and no button is held (and a window the mouse has left that
    /// it has).
    fn hover(&mut self, x: i32, y: i32) {
        if self.dragging.is_some() || self.buttons & mouse::LEFT_BUTTON != 0 || self.start.open {
            return;
        }
        let over = self.focused().filter(|&index| self.windows[index].content_contains(x, y) && !self.over_shell(x, y));
        let over_id = over.map(|index| self.windows[index].id);
        if over_id != self.pointer_in {
            if let Some(index) = self.pointer_in.and_then(|id| self.windows.iter().position(|w| w.id == id)) {
                self.windows[index].app.mouse_left();
            }
            self.pointer_in = over_id;
        }
        if let Some(index) = over {
            let (cx, cy) = self.windows[index].content_point(x, y);
            let action = self.windows[index].app.mouse_move(cx, cy);
            self.apply(index, action);
        }
    }

    /// Tells windows when they come to the front (and get the keyboard),
    /// and when they stop being there.
    fn tell_focus(&mut self) {
        let now = self.focused().map(|index| self.windows[index].id);
        if now == self.told_focus {
            return;
        }
        if let Some(index) = self.told_focus.and_then(|id| self.windows.iter().position(|w| w.id == id)) {
            self.release_held(index);
            self.windows[index].app.focus_changed(false);
        }
        if let Some(index) = self.focused() {
            self.windows[index].app.focus_changed(true);
        }
        self.told_focus = now;
    }

    fn drag_to(&mut self, x: i32, y: i32) {
        if matches!(self.dragging, Some(Drag::Carry)) {
            return self.carry_to(x, y);
        }
        // Held on a desktop icon and moved: picked up (not a drive).
        if self.dragging.is_none()
            && let Some((index, px, py)) = self.shelf.press
            && (x - px).abs() + (y - py).abs() > carry::CARRY_DISTANCE
        {
            self.shelf.press = None;
            if let Some(item) = self.shelf.items.get(index).filter(|item| item.kind != shelf::ItemKind::Drive) {
                let path = item.path.clone();
                return self.start_carry(path);
            }
        }
        if matches!(self.dragging, Some(Drag::Volume)) {
            return self.volume_drag(x);
        }
        if matches!(self.dragging, Some(Drag::Panel(_))) {
            return self.drag_popup(x);
        }
        if let Some(Drag::Content { id }) = self.dragging {
            if let Some(index) = self.windows.iter().position(|w| w.id == id) {
                let (cx, cy) = self.windows[index].content_point(x, y);
                let action = self.windows[index].app.mouse_move(cx, cy);
                self.apply(index, action);
            }
            return;
        }
        let (max_y, screen_width, screen_height) = (self.height - TITLE_HEIGHT, self.width, self.height);
        let Some(index) = self.focused() else { return };
        let before = self.drag_area(index);
        let target = self.snap_target(x, y).filter(|_| self.windows[index].resizable);
        let window = &mut self.windows[index];
        match &mut self.dragging {
            Some(Drag::Move { grab_x, grab_y }) => {
                // Pulling a snapped window away gives it back its size, still
                // held at the same place along its title bar.
                let pressed_at = (window.x + *grab_x, window.y + *grab_y);
                if window.snap.is_some()
                    && (x - pressed_at.0).abs() + (y - pressed_at.1).abs() > 4
                    && let Some((_, _, width, height)) = window.restore.take()
                {
                    *grab_x = (*grab_x * (width as i32 + 2) / window.width().max(1)).clamp(0, width as i32);
                    window.snap = None;
                    window.morph = None;
                    window.snapshot = None;
                    window.resize(width, height);
                }
                if window.snap.is_some() {
                    return;
                }
                window.x = x - *grab_x;
                // Keep the title bar below the menu bar, where it can be grabbed.
                window.y = (y - *grab_y).clamp(WORK_TOP, max_y);
            }
            Some(Drag::Resize { edges, from, start, to }) => {
                // The edges held follow the mouse; the others stay put.
                let (dx, dy) = (x.min(screen_width - 1) - from.0, y.min(screen_height - 1) - from.1);
                let (sx, sy, sw, sh) = (start.0, start.1, start.2 as i32, start.3 as i32);
                let mut width = match () {
                    _ if *edges & edge::RIGHT != 0 => sw + dx,
                    _ if *edges & edge::LEFT != 0 => sw - dx,
                    _ => sw,
                };
                let mut height = match () {
                    _ if *edges & edge::BOTTOM != 0 => sh + dy,
                    _ if *edges & edge::TOP != 0 => sh - dy,
                    _ => sh,
                };
                // (A top edge stops at the menu bar.)
                if *edges & edge::TOP != 0 {
                    height = height.min(sy + sh - WORK_TOP);
                }
                let (min_width, min_height) = window.app.min_size();
                let (max_width, max_height) = window.app.max_size();
                let limit = |size: i32, min: usize, max: usize, least: usize| {
                    let size = (size.max(0) as usize).max(min).max(least);
                    if max > 0 { size.min(max.max(least)) } else { size }
                };
                width = limit(width, min_width, max_width, MIN_SIZE.0) as i32;
                height = limit(height, min_height, max_height, MIN_SIZE.1) as i32;
                let nx = if *edges & edge::LEFT != 0 { sx + sw - width } else { sx };
                let ny = if *edges & edge::TOP != 0 { sy + sh - height } else { sy };
                *to = (nx, ny, width as usize, height as usize);
            }
            Some(Drag::Content { .. } | Drag::Volume | Drag::Panel(_) | Drag::Carry) | None => return,
        }
        let after = self.drag_area(index);
        self.damage(before);
        self.damage(after);
        let preview = if matches!(self.dragging, Some(Drag::Move { .. })) { target } else { None };
        self.show_snap_preview(preview);
    }

    /// What moving or resizing window `index` affects: the window, and the
    /// outline showing its new size.
    fn drag_area(&self, index: usize) -> Rect {
        let window = &self.windows[index];
        match self.dragging {
            Some(Drag::Resize { to, .. }) => union(window.reach(), grow(window.frame_for(to), 2)),
            _ => window.reach(),
        }
    }

    fn release(&mut self) {
        self.shelf.press = None;
        match self.dragging.take() {
            Some(Drag::Resize { to, .. }) => {
                if let Some(index) = self.focused() {
                    let outline = self.windows[index].frame_for(to);
                    self.damage(grow(outline, 2));
                    self.damage_window(index);
                    let window = &mut self.windows[index];
                    (window.restore, window.snap) = (None, None);
                    (window.x, window.y) = (to.0, to.1);
                    window.resize(to.2, to.3);
                    self.damage_window(index);
                }
            }
            Some(Drag::Content { id }) => {
                if let Some(index) = self.windows.iter().position(|w| w.id == id) {
                    let (cx, cy) = self.windows[index].content_point(self.cursor.0, self.cursor.1);
                    let action = self.windows[index].app.mouse_up(cx, cy);
                    self.apply(index, action);
                }
            }
            Some(Drag::Move { .. }) => {
                if let (Some(snap), Some(index)) = (self.snap_preview, self.focused()) {
                    self.show_snap_preview(None);
                    self.snap(index, Some(snap));
                }
            }
            Some(Drag::Carry) => self.drop_carried(),
            Some(Drag::Volume | Drag::Panel(_)) | None => {}
        }
    }

    fn click(&mut self, x: i32, y: i32) {
        if self.overview_open() {
            return self.overview_click(x, y);
        }
        if self.popup_click(x, y) {
            return;
        }
        if self.start.open {
            if inside(self.start_panel(), x, y) {
                return self.start_click(x, y);
            }
            // A click anywhere else closes Start (the Start button in the
            // dock too, which would otherwise open it again).
            return self.open_start(false);
        }
        if self.island_click(x, y) || self.bar_click(x, y) || self.dock_click(x, y) {
            return;
        }

        let Some(index) = self.windows.iter().rposition(|w| w.contains(x, y)) else {
            // The desktop itself: its icons.
            return self.shelf_click(x, y);
        };
        self.focus(index);
        let index = self.windows.len() - 1;
        let window = &mut self.windows[index];
        match window.title_button_at(x, y) {
            Some(TitleButton::Close) => return self.close_window(index),
            Some(TitleButton::Maximize) => return self.toggle_maximize(index),
            Some(TitleButton::Minimize) => return self.minimize(index),
            None => {}
        }
        if window.resizable && inside(window.grip(), x, y) {
            let start = (window.x, window.y, window.content.width, window.content.height);
            self.dragging = Some(Drag::Resize { edges: edge::RIGHT | edge::BOTTOM, from: (x, y), start, to: start });
            return;
        }
        if y < window.y + window.top() {
            let now = interrupts::ticks();
            let id = window.id;
            let (grab_x, grab_y) = (x - window.x, y - window.y);
            if window.resizable
                && self.last_title_click.is_some_and(|(last, at)| last == id && now - at <= DOUBLE_CLICK)
            {
                self.last_title_click = None;
                return self.toggle_maximize(index);
            }
            self.last_title_click = Some((id, now));
            self.dragging = Some(Drag::Move { grab_x, grab_y });
            return;
        }
        if window.content_contains(x, y) {
            self.dragging = Some(Drag::Content { id: window.id });
            let (cx, cy) = window.content_point(x, y);
            let action = window.app.click(cx, cy);
            self.apply(index, action);
        }
    }

    /// A window's dock icon: restores the window if minimized, minimizes it
    /// if it's in front, and brings it forward otherwise.
    fn window_clicked(&mut self, index: usize) {
        if self.windows[index].minimized {
            self.unminimize(index);
        } else if self.focused() == Some(index) {
            self.minimize(index);
        } else {
            self.focus(index);
        }
    }

    /// Lets apps update and removes windows their programs closed; once a
    /// second, also updates the clock and looks for news for the island.
    fn refresh(&mut self) {
        self.adopt_new_windows();
        self.save_volume();
        if let Some((power, first_new)) = self.powering {
            // Windows opened since shutting down began are asked to close too.
            for index in (0..self.windows.len()).rev() {
                if self.windows[index].id >= first_new && self.windows[index].app.close() {
                    self.leave_ghost(index, None, anim::SMOOTH);
                    self.windows.remove(index);
                    self.damage_all();
                }
            }
            self.powering = Some((power, self.next_id));
            if self.windows.iter().all(|w| w.app.closed()) && self.ghosts.is_empty() {
                self.power_now(power);
            }
        }
        let focused_id = self.focused().map(|i| self.windows[i].id);
        for index in (0..self.windows.len()).rev() {
            if self.windows[index].app.closed() {
                if !self.windows[index].minimized {
                    self.leave_ghost(index, None, anim::SMOOTH);
                }
                self.damage_window(index);
                self.windows.remove(index);
                self.damage(self.bar_reach());
                if let Some(front) = self.focused() {
                    self.damage_window(front);
                }
            }
        }
        if self.focused().map(|i| self.windows[i].id) != focused_id {
            self.dragging = None;
        }
        self.tell_focus();
        // Bluetooth's panel follows it as it goes (the digits typed on a
        // keyboard being paired, say).
        if let Some(popup::Popup { kind: popup::Kind2::Bluetooth(panel), .. }) = &mut self.popup {
            let changed = crate::bluetooth::take_changed();
            if changed || !panel.looked {
                panel.look();
            }
            if changed {
                self.damage_popup();
                // (Something else may be under the pointer now.)
                self.update_hover();
            }
        }
        let now = interrupts::ticks();
        let second = now >= self.next_second;
        if second {
            self.next_second = now + interrupts::TIMER_HZ;
            // Waiting for the drive with the account (a USB stick starting
            // up): once it's there, the lock screen for it.
            if let Some(next) = self.lock.as_ref().and_then(Lock::recheck) {
                self.lock = next;
                self.damage_all();
            }
            self.update_clock();
            self.watch_devices();
            self.dim_when_idle();
            self.rescan_shelf();
        }
        for index in 0..self.windows.len() {
            let window = &mut self.windows[index];
            // A program can allow resizing after its window appears.
            let resizable = window.app.resizable();
            if resizable != window.resizable {
                window.resizable = resizable;
                let title_bar = window.title_bar();
                self.damage(title_bar);
            }
            let window = &mut self.windows[index];
            if let Some(title) = window.app.title() {
                window.title = title;
                let title_bar = window.title_bar();
                self.damage(title_bar);
                self.damage(self.bar_reach());
            }
            let window = &mut self.windows[index];
            if window.app.refresh(second) {
                window.app.paint(&mut window.content);
                let content = window.content_rect();
                self.damage(content);
            }
            // A program can ask Genesis to draw its title bar late, or stop.
            let frameless = self.windows[index].app.frameless();
            if frameless != self.windows[index].frameless {
                self.damage_window(index);
                let window = &mut self.windows[index];
                (window.frameless, window.snapshot) = (frameless, None);
                self.damage_window(index);
            }
        }
        self.window_requests();
    }

    /// Does what programs drawing their own title bars asked of their
    /// windows.
    fn window_requests(&mut self) {
        let mut asked: Vec<(usize, Request)> = Vec::new();
        for window in &mut self.windows {
            let id = window.id;
            asked.extend(window.app.requests().into_iter().map(|request| (id, request)));
        }
        for (id, request) in asked {
            if let Some(index) = self.windows.iter().position(|w| w.id == id) {
                self.window_request(index, request);
            }
        }
    }

    fn window_request(&mut self, index: usize, request: Request) {
        let id = self.windows[index].id;
        // Moving and resizing go with the mouse: only while its left button
        // is still held from a press in the window.
        let held = self.buttons & mouse::LEFT_BUTTON != 0 && matches!(self.dragging, Some(Drag::Content { id: on }) if on == id);
        match request {
            Request::Move | Request::Resize(_) if !held || self.lock.is_some() => {}
            Request::Move => {
                // The mouse is the desktop's until the button comes up: the
                // program sees it leave.
                let window = &mut self.windows[index];
                window.app.mouse_left();
                let (x, y) = self.cursor;
                self.dragging = Some(Drag::Move { grab_x: x - window.x, grab_y: y - window.y });
                self.pointer_in = None;
            }
            Request::Resize(edges) => {
                let window = &mut self.windows[index];
                if window.resizable {
                    window.app.mouse_left();
                    let start = (window.x, window.y, window.content.width, window.content.height);
                    self.dragging = Some(Drag::Resize { edges, from: self.cursor, start, to: start });
                    self.pointer_in = None;
                }
            }
            // (Asked to be as it is, it's told again: it waits to hear.)
            Request::Maximize(maximize) => {
                let window = &self.windows[index];
                if maximize != window.maximized() && window.resizable {
                    self.snap(index, maximize.then_some(Snap::Full));
                } else {
                    self.windows[index].reconfigure();
                    let content = self.windows[index].content_rect();
                    self.damage(content);
                }
            }
            Request::Minimize => {
                if !self.windows[index].minimized {
                    self.minimize(index);
                }
            }
            Request::Menu(x, y) => {
                let (cx, cy, _, _) = self.windows[index].content_rect();
                let items = self.window_menu(id);
                if !self.windows[index].minimized && !items.is_empty() {
                    self.open_popup(PopupKind::Menu(popup::Menu { at: (cx + x, cy + y), items }));
                }
            }
            // It drew itself another size: the window becomes that size,
            // where it is.
            Request::Size(width, height) => {
                let window = &self.windows[index];
                if (width, height) != (window.content.width, window.content.height) {
                    self.damage_window(index);
                    let window = &mut self.windows[index];
                    window.content = Surface::new(width, height);
                    window.app.paint(&mut window.content);
                    window.snapshot = None;
                    self.damage_window(index);
                }
            }
        }
    }

    fn update_clock(&mut self) {
        let time = rtc::now();
        let clock = if self.settings.clock_24 {
            format!("{:02}:{:02}", time.hour, time.minute)
        } else {
            let hour = match time.hour % 12 {
                0 => 12,
                hour => hour,
            };
            format!("{hour}:{:02} {}", time.minute, if time.hour < 12 { "AM" } else { "PM" })
        };
        if clock != self.clock {
            const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
            const MONTHS: [&str; 12] = [
                "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
                "November", "December",
            ];
            let day = DAYS[weekday(time.year as i32, time.month as i32, time.day as i32)];
            let month = MONTHS.get(time.month as usize - 1).copied().unwrap_or("?");
            self.date = format!("{} {} {}", &day[..3], time.day, &month[..3]);
            self.long_date = format!("{day}, {} {month}", time.day);
            self.clock = clock;
            if self.lock.is_some() {
                self.damage_all();
            } else {
                self.damage(self.bar_reach());
                self.damage(self.island_reach());
            }
        }
    }

    /// After two minutes without a key or a move (and nothing playing, as
    /// a video would be), the screen dims to a third of its brightness; two
    /// more on the battery, or eight on the charger, and it's off. (With
    /// the battery saver on, after 30 seconds, and 90 more.)
    fn dim_when_idle(&mut self) {
        if self.dark || !crate::backlight::available() || crate::audio::playing() {
            return;
        }
        let now = interrupts::ticks();
        let past = |since: u64, ms: u64| now.saturating_sub(since) * 1000 / interrupts::TIMER_HZ >= ms;
        let (dim_after, off_after) = match crate::energy::saver_active() {
            true => (30_000, 90_000),
            false if crate::energy::on_battery() => (120_000, 120_000),
            false => (120_000, 480_000),
        };
        match self.dimmed {
            None if past(self.last_input, dim_after) => {
                if let Some(level) = crate::backlight::level() {
                    self.dimmed = Some((level, now));
                    crate::backlight::set((level / 3).max(1));
                }
            }
            Some((_, since)) if past(since, off_after) => {
                self.dark = true;
                crate::backlight::off();
            }
            _ => {}
        }
    }

    /// A key or a move: the screen comes back if it was dimmed, or off.
    fn input_seen(&mut self) {
        self.last_input = interrupts::ticks();
        if core::mem::take(&mut self.dark) {
            self.damage_all();
        }
        if let Some((level, _)) = self.dimmed.take() {
            crate::backlight::set(level);
        }
    }

    /// Tells the island when a drive is plugged in or taken out, and Wi-Fi's
    /// and Bluetooth's news; keeps the top bar's network up to date.
    fn watch_devices(&mut self) {
        // A screenshot saved (or not).
        match super::screenshot::finished() {
            Some(Ok(path)) => {
                let shown = path.strip_prefix("/data/").unwrap_or(&path);
                let notice = Notice::new(island::Badge::App(Icon::Picture), String::from("Screenshot saved"), UI.ellipsize(shown, 420));
                self.notify(notice, 4000);
            }
            Some(Err(why)) => {
                let notice = Notice::new(island::Badge::App(Icon::Picture), String::from("Couldn't save the screenshot"), why);
                self.notify(notice, 4000);
            }
            None => {}
        }
        // Wi-Fi's news (networks found, joined, what went wrong); and its
        // panel kept up to date while it's open.
        if let Some((title, detail)) = crate::wifi::take_news() {
            let detail = UI.ellipsize(&detail, 420);
            self.notify(Notice::new(island::Badge::Symbol(Symbol::Wifi), title, detail), 6000);
        }
        // Bluetooth's: a device paired, or why it stopped.
        crate::bluetooth::watch();
        if let Some((title, detail)) = crate::bluetooth::take_news() {
            let detail = UI.ellipsize(&detail, 420);
            self.notify(Notice::new(island::Badge::Symbol(Symbol::Bluetooth), title, detail), 4000);
        }
        if self.popup.as_ref().is_some_and(|p| matches!(p.kind, popup::Kind2::Wifi(_) | popup::Kind2::Bluetooth(_) | popup::Kind2::Control)) {
            self.damage(self.popup_reach());
        }
        // The network connecting or going shows in the top bar's symbol,
        // not the island.
        let network = net::with(|net| (net.link_up(), net.ip()));
        if let (Some(before), Some(now)) = (self.network, network)
            && before != now
        {
            self.damage(self.bar_reach());
        }
        if network.is_some() {
            self.network = network;
        }
        let drives: Vec<String> = fs::mounts().iter().map(|m| m.name.to_string()).collect();
        if let Some(before) = &self.drives {
            let added = drives.iter().find(|d| !before.contains(d)).cloned();
            let removed = before.iter().find(|d| !drives.contains(d)).cloned();
            if let Some(drive) = added {
                self.notify(Notice::new(island::Badge::Symbol(Symbol::Drive), String::from("Drive connected"), format!("/{drive}")), 3000);
            } else if let Some(drive) = removed {
                self.notify(Notice::new(island::Badge::Symbol(Symbol::Drive), String::from("Drive removed"), format!("/{drive}")), 3000);
            }
        }
        self.drives = Some(drives);
        self.watch_battery();
    }

    /// The battery: shown along the top, and, getting low, the island says
    /// so at 20%, 10% and 5%.
    fn watch_battery(&mut self) {
        // The battery saver coming on or going off.
        if crate::energy::take_saver_news() {
            let on = crate::energy::saver_active();
            let percent = self.battery.map_or(0, |b| b.percent);
            let badge = island::Badge::Symbol(Symbol::Battery { percent, charging: false });
            let detail = if on { "The screen dims sooner, and the processor saves power" } else { "Back to normal" };
            self.notify(Notice::new(badge, String::from(if on { "Battery saver on" } else { "Battery saver off" }), String::from(detail)), 4000);
        }
        if !crate::laptop::take_news() {
            return;
        }
        let battery = crate::laptop::battery();
        self.battery = battery;
        self.damage(self.bar_reach());
        let Some(battery) = battery else { return };
        if battery.plugged_in {
            self.battery_warned = 0;
            return;
        }
        let warning = [(5, "Battery almost empty", "Save your work and plug in"), (10, "Battery very low", "Plug in now"), (20, "Battery low", "Plug in soon")]
            .into_iter()
            .find(|&(level, _, _)| battery.percent <= level);
        if let Some((level, title, advice)) = warning
            && (self.battery_warned == 0 || level < self.battery_warned)
        {
            self.battery_warned = level;
            let left = battery.minutes.map(|m| format!(" · about {} left", duration(m))).unwrap_or_default();
            let badge = island::Badge::Symbol(Symbol::Battery { percent: battery.percent, charging: false });
            let notice = Notice::new(badge, String::from(title), format!("{}%{left} · {advice}", battery.percent));
            self.notify(notice, 8000);
        }
    }

    /// The battery's state in the island (a click on it along the top).
    fn show_battery(&mut self) {
        let Some(battery) = self.battery else { return };
        let time = battery.minutes.filter(|&m| m > 0 && m < 24 * 60).map(duration);
        let detail = match (battery.charging, battery.plugged_in, time) {
            (true, _, Some(time)) => format!("Charging · full in about {time}"),
            (true, _, None) => String::from("Charging"),
            (false, true, _) => String::from("Plugged in · not charging"),
            (false, false, Some(time)) => format!("On battery · about {time} left"),
            (false, false, None) => String::from("On battery"),
        };
        let watts = battery.milliwatts.filter(|&mw| mw > 0 && !battery.plugged_in).map(|mw| format!(" · {}.{} W", mw / 1000, mw % 1000 / 100)).unwrap_or_default();
        let saver = if crate::energy::saver_active() { " · battery saver" } else { "" };
        let detail = format!("{detail}{watts}{saver}");
        let badge = island::Badge::Symbol(Symbol::Battery { percent: battery.percent, charging: battery.charging });
        self.notify(Notice::new(badge, format!("Battery {}%", battery.percent), detail), 4000);
    }

    /// The power button: the launcher opens with Shut down ready to
    /// confirm, and a second press shuts down. Locked (or at the sign-in
    /// screen), it shuts down at once if no program's window is open; with
    /// one open, it does nothing (it may hold unsaved work, which nobody's
    /// there to save).
    fn power_button(&mut self) {
        if self.lock.is_some() {
            if !self.windows.iter().any(|w| w.app.is_program()) {
                self.power_now(Power::ShutDown);
            }
            return;
        }
        if self.powering.is_some() {
            return;
        }
        if self.start.open && self.start_armed() == Some(Power::ShutDown) {
            self.start_power(Power::ShutDown);
            return;
        }
        if self.overview_open() {
            self.close_overview(None);
        }
        self.open_start(true);
        self.arm_power(Power::ShutDown);
    }

    /// Moves everything that's moving on to now, and marks where it was and
    /// is to be drawn again.
    fn animate(&mut self) {
        // Signing in: the password is being checked on a thread of its own.
        if let Some((done, area)) = self.lock.as_mut().filter(|lock| lock.checking()).map(|lock| (lock.poll(), lock.busy_area(self.width, self.height))) {
            match done {
                Some(true) => self.unlocked(),
                Some(false) => self.damage_all(),
                None => self.damage(area),
            }
        }
        if self.fade.is_some() {
            if self.fade.as_ref().is_some_and(Fade::over) {
                self.fade = None;
            }
            self.damage_all();
        }
        let focused = self.focused();
        for index in 0..self.windows.len() {
            let before = self.windows[index].reach();
            let window = &mut self.windows[index];
            let mut moved = window.appear.step();
            if let Some((_, progress)) = &mut window.morph {
                moved |= progress.step();
                if !progress.moving() {
                    window.morph = None;
                }
            }
            if !moved {
                window.snapshot = None;
                continue;
            }
            if window.animating() && window.snapshot.is_none() {
                let picture = render_window(&self.glass, &self.windows[index], focused == Some(index));
                self.windows[index].snapshot = Some(picture);
            }
            let after = self.windows[index].reach();
            self.damage(union(before, after));
        }
        let mut gone = Vec::new();
        for (index, ghost) in self.ghosts.iter_mut().enumerate() {
            if !ghost.progress.step() || ghost.progress.get() >= 995 {
                gone.push(index);
            }
        }
        let reaches: Vec<Rect> = self.ghosts.iter().map(Ghost::reach).collect();
        for reach in reaches {
            self.damage(reach);
        }
        for index in gone.into_iter().rev() {
            self.ghosts.remove(index);
        }
        if let Some(area) = self.animate_island() {
            self.damage(area);
        }
        if let Some(area) = self.animate_dock() {
            self.damage(area);
            // Icons swelling and sliding under a still pointer change which
            // one it's on.
            self.update_hover();
        }
        if let Some(area) = self.animate_start() {
            self.damage(area);
        }
        if let Some(area) = self.animate_popup() {
            self.damage(area);
        }
        self.animate_overview();
        self.watch_green_buttons();
    }

    /// Resting the pointer on a window's green button offers snap layouts;
    /// moving away from both closes them.
    fn watch_green_buttons(&mut self) {
        let (x, y) = self.cursor;
        let under = (self.dragging.is_none() && self.lock.is_none() && !self.start.open && !self.overview_open())
            .then(|| self.windows.iter().rev().find(|w| w.contains(x, y)))
            .flatten()
            .filter(|w| w.resizable && w.title_button_at(x, y) == Some(TitleButton::Maximize))
            .map(|w| w.id);
        let showing = match &self.popup {
            Some(popup) if !popup.closing => match popup.kind {
                PopupKind::Layouts { window } => Some(window),
                _ => return,
            },
            _ => None,
        };
        match (under, showing) {
            (Some(id), None) => {
                let now = interrupts::ticks();
                match self.layout_hover {
                    Some((hovered, since)) if hovered == id => {
                        if now >= since + popup::LAYOUT_DELAY_MS * interrupts::TIMER_HZ / 1000 {
                            self.layout_hover = None;
                            self.open_popup(PopupKind::Layouts { window: id });
                        }
                    }
                    _ => self.layout_hover = Some((id, now)),
                }
            }
            (None, Some(_)) => {
                self.layout_hover = None;
                let near = self.popup_drawn().is_some_and(|r| inside(grow(r, 12), x, y));
                if !near {
                    self.close_popup();
                }
            }
            (None, None) => self.layout_hover = None,
            (Some(_), Some(_)) => {}
        }
    }

    /// What can be done with window `id`: from its title bar, or the app's
    /// name at the top left.
    fn window_menu(&self, id: usize) -> Vec<MenuItem> {
        let item = |label: &str, action: Option<MenuAction>| MenuItem { label: String::from(label), action, divider: false };
        let Some(window) = self.windows.iter().find(|w| w.id == id) else { return Vec::new() };
        let mut items = alloc::vec![item("Minimize", Some(MenuAction::Minimize(id)))];
        if window.resizable {
            items.push(item(if window.maximized() { "Restore" } else { "Maximize" }, Some(MenuAction::ToggleMaximize(id))));
            items.push(item("Snap to the left half", Some(MenuAction::Snap(id, Snap::Left))));
            items.push(item("Snap to the right half", Some(MenuAction::Snap(id, Snap::Right))));
        }
        if let Some(last) = items.last_mut() {
            last.divider = true;
        }
        items.push(item("Close", Some(MenuAction::Close(id))));
        items
    }

    /// The right or middle button went down or up over a window's content:
    /// the window hears.
    fn other_button(&mut self, x: i32, y: i32, button: Button, pressed: bool) {
        if self.lock.is_some() || self.start.open {
            return;
        }
        if let Some(index) = self.windows.iter().rposition(|w| w.contains(x, y))
            && self.windows[index].content_contains(x, y)
        {
            let (cx, cy) = self.windows[index].content_point(x, y);
            let action = self.windows[index].app.other_button(cx, cy, button, pressed);
            self.apply(index, action);
        }
    }

    /// The right mouse button: a menu of what can be done with whatever is
    /// under the pointer.
    fn right_click(&mut self, x: i32, y: i32) {
        if self.lock.is_some() || self.overview_open() || self.start.open {
            return;
        }
        if self.popup_open() {
            return self.close_popup();
        }
        let item = |label: &str, action: Option<MenuAction>| MenuItem { label: String::from(label), action, divider: false };
        let mut items: Vec<MenuItem> = Vec::new();
        if let Some(slot) = self.dock_slot_at(x, y) {
            items = self.dock_menu(slot);
        } else if inside(self.bar_rect(), x, y) || inside(self.island_rect(), x, y) {
            return;
        } else if let Some(window) = self.windows.iter().rev().find(|w| w.contains(x, y)) {
            // On its content: the app's (a Linux program's menu, say).
            if y >= window.y + window.top() {
                return self.other_button(x, y, Button::Right, true);
            }
            items = self.window_menu(window.id);
        } else if let Some(index) = self.shelf_at(x, y) {
            let icon = self.shelf.items[index].clone();
            self.shelf.selected = Some(index);
            self.damage(self.shelf_reach());
            let mut heading = item(&icon.name, None);
            heading.divider = true;
            items.push(heading);
            items.push(item("Open", Some(MenuAction::Open(icon.path.clone()))));
            if icon.kind == shelf::ItemKind::File
                && let Some((folder, _)) = icon.path.rsplit_once('/')
            {
                items.push(item("Show in Files", Some(MenuAction::Open(String::from(folder)))));
            }
        } else {
            items.push(item("New folder", Some(MenuAction::NewFolder)));
            items.push(item("Open Terminal", Some(MenuAction::Launch(Launch::App(Kind::Terminal)))));
            let mut wallpaper = item("Change wallpaper…", Some(MenuAction::Launch(Launch::Window("settings"))));
            wallpaper.divider = true;
            items.push(wallpaper);
            items.push(item(if self.shelf.shown { "Hide desktop icons" } else { "Show desktop icons" }, Some(MenuAction::ToggleIcons)));
        }
        if !items.is_empty() {
            self.open_popup(PopupKind::Menu(popup::Menu { at: (x, y), items }));
        }
    }

    /// Draws the `area` of the frame that changed: the wallpaper, the
    /// windows that reach into it, and the menu bar, dock, Start and island
    /// on top.
    fn compose(&mut self, area: Rect) {
        let (x, y, w, h) = area;
        self.frame.set_clip(x, y, w, h);
        if let Some(lock) = &self.lock {
            if self.backdrop.is_none() {
                self.backdrop = Some(wallpaper::backdrop(&self.wallpaper));
            }
            let backdrop = self.backdrop.as_ref().expect("made just now");
            lock.draw(&mut self.frame, backdrop, &self.clock, &self.long_date, self.cursor);
            if let Some(fade) = &self.fade {
                self.frame.mix_part(&fade.from, area, fade.amount());
            }
            self.frame.reset_clip();
            return;
        }
        // Whatever a window in front hides completely here isn't drawn: the
        // windows behind it, and the wallpaper and desktop icons if it
        // covers all of the area (an app filling the screen, say).
        let overview = self.overview_visible();
        let wallpaper_hidden = !overview && hidden_by(&self.windows, area);
        if !wallpaper_hidden {
            let _time = profile::span(Part::Wallpaper);
            self.frame.blit_part(&self.wallpaper, area, x, y);
        }
        let focused = self.focused();
        if overview {
            let _time = profile::span(Part::Moving);
            self.draw_overview();
        } else {
            if !wallpaper_hidden && overlap(self.shelf_reach(), area) {
                let _time = profile::span(Part::Icons);
                self.draw_shelf();
            }
            for (index, window) in self.windows.iter().enumerate().filter(|(_, w)| !w.minimized) {
                if overlap(window.reach(), area) && !hidden_by(&self.windows[index + 1..], intersect(window.reach(), area)) {
                    draw_window(&mut self.frame, &self.glass, window, Some(index) == focused, self.cursor);
                }
            }
        }
        for ghost in self.ghosts.iter().filter(|_| self.overview.is_none()) {
            let _time = profile::span(Part::Moving);
            if overlap(ghost.reach(), area) {
                let (rect, alpha) = ghost.drawn();
                let radius = ghost.radius * rect.2 / ghost.from.2.max(1);
                draw_window_shadow(&mut self.frame, rect, radius, ghost.focused, alpha);
                self.frame.blit_scaled(&ghost.picture, rect, radius, alpha);
            }
        }
        if let Some(snap) = self.snap_preview {
            // Where the dragged window will go: a tinted pane, outlined.
            let (x, y, w, h) = grow(self.snap_frame(snap), -8);
            let p = palette();
            self.frame.round_rect(x, y, w, h, WINDOW_RADIUS, p.accent, 46, corners::ALL);
            self.frame.round_outline(x, y, w, h, WINDOW_RADIUS, p.accent, 200);
            self.frame.round_outline(x + 1, y + 1, w - 2, h - 2, WINDOW_RADIUS - 1, WHITE, 40);
        }
        if let (Some(Drag::Resize { to, .. }), Some(index)) = (self.dragging, focused) {
            let (x, y, w, h) = self.windows[index].frame_for(to);
            self.frame.round_rect(x, y, w, h, WINDOW_RADIUS, palette().accent, 24, corners::ALL);
            self.frame.round_outline(x, y, w, h, WINDOW_RADIUS, palette().accent, 255);
        }
        // (Only what the area reaches: glass costs a blur each time.)
        {
            let _time = profile::span(Part::Top);
            self.draw_bar();
        }
        if overlap(self.dock_reach(), area) {
            let _time = profile::span(Part::Shelf);
            self.draw_dock();
        }
        if self.start.visible() && overlap(self.start_reach(), area) {
            let _time = profile::span(Part::Launcher);
            self.draw_start();
        }
        if self.popup.is_some() && overlap(self.popup_reach(), area) {
            let _time = profile::span(Part::Popup);
            self.draw_popup();
        }
        if overlap(self.island_reach(), area) {
            let _time = profile::span(Part::Island);
            self.draw_island();
        }
        self.draw_carried(area);
        // Switching looks: the last one fading away over the new.
        if let Some(fade) = &self.fade {
            self.frame.mix_part(&fade.from, area, fade.amount());
        }
        self.frame.reset_clip();
    }

    /// The part of the screen that lights up when `hover` (a `hover_key`)
    /// is under the mouse.
    fn hover_area(&self, hover: u64) -> Rect {
        match hover {
            2999..4000 => (0, 0, self.width, self.height),
            4000..5000 => self.popup_reach(),
            1..900 => self.start_panel_drawn(),
            900..950 => self.island_reach(),
            950..2000 => self.bar_reach(),
            2000..10_000 => self.dock_reach(),
            10_000.. => {
                let id = ((hover - 10_000) / 8) as usize;
                self.windows.iter().find(|w| w.id == id).map_or((0, 0, 0, 0), Window::title_bar)
            }
            _ => (0, 0, 0, 0),
        }
    }

    /// Copies the `area` of the frame to the screen, with the pointer on
    /// top. The part under the pointer is put together in a little picture
    /// first, so the
    /// screen is written once, never read (reading screen memory is very
    /// slow on real PCs), and never shows the area without its pointer.
    fn present(&mut self, area: Rect) {
        let (x, y, w, h) = area;
        if let Some(frames) = &mut self.by_gpu {
            frames.changed(area);
        }
        let size = 2 * CURSOR_REACH + 20;
        let pointer = (self.cursor.0 - CURSOR_REACH, self.cursor.1 - CURSOR_REACH, size, size);
        if !overlap(pointer, area) {
            // The pointer isn't here: straight to the screen, one copy
            // instead of two. (Where it was drawn before is put right by
            // `show_cursor`, which always follows.)
            self.screen.blit_part(&self.frame, area, x, y);
            return;
        }
        // Around the pointer's square, straight from the frame (up to four
        // strips, none written twice)...
        let under @ (ux, uy, uw, uh) = intersect(pointer, area);
        for part in [(x, y, w, uy - y), (x, uy + uh, w, y + h - (uy + uh)), (x, uy, ux - x, uh), (ux + uw, uy, x + w - (ux + uw), uh)] {
            if part.2 > 0 && part.3 > 0 {
                self.screen.blit_part(&self.frame, part, part.0, part.1);
            }
        }
        // ...and the square itself, with the pointer drawn on, from a
        // little picture of its own (the screen is only written, never read:
        // reading screen memory is very slow on real PCs).
        let (cx, cy) = self.cursor;
        let over_grip = self.dragging.is_none()
            && !self.start.open
            && self.focused().is_some_and(|i| self.windows[i].resizable && inside(self.windows[i].grip(), cx, cy));
        let resizing = matches!(self.dragging, Some(Drag::Resize { .. })) || over_grip;
        self.pointer_patch.blit_part(&self.frame, under, 0, 0);
        self.pointer_patch.set_clip(0, 0, uw, uh);
        draw_cursor(&mut self.pointer_patch, cx - ux, cy - uy, resizing);
        self.pointer_patch.reset_clip();
        self.screen.blit_part(&self.pointer_patch, (0, 0, uw, uh), ux, uy);
    }

    /// Moves the pointer on the screen: the frame never has it, so this
    /// only means putting back the frame where it was, and the frame with
    /// the pointer where it is (in one go when the two overlap).
    fn show_cursor(&mut self) {
        let size = 2 * CURSOR_REACH + 20;
        let around = |(x, y): (i32, i32)| (x - CURSOR_REACH, y - CURSOR_REACH, size, size);
        let (old, new) = (around(self.drawn_cursor), around(self.cursor));
        if overlap(old, new) {
            self.present(union(old, new));
        } else {
            self.present(old);
            self.present(new);
        }
        self.drawn_cursor = self.cursor;
    }

    /// What's under the mouse that lights up when hovered: when it changes,
    /// the frame must be drawn again; otherwise only the pointer moves.
    /// Start's power buttons are 1 and 2, its search box 3 and its apps 10
    /// on; the island 900 on, the menu bar 950 on, the dock's icons 2000
    /// on, and windows 10,000 on.
    fn hover_key(&self, x: i32, y: i32) -> u64 {
        if self.overview_open() {
            return self.overview_hover_key(x, y);
        }
        if let Some(key) = self.popup_hover_key(x, y) {
            return key;
        }
        if self.start.open {
            return self.start_hover_key(x, y);
        }
        if let Some(key) = self.island_hover_key(x, y) {
            return key;
        }
        if inside(self.bar_rect(), x, y) {
            return self.bar_hover_key(x, y);
        }
        if let Some(key) = self.dock_hover_key(x, y) {
            return key;
        }
        if let Some(window) = self.windows.iter().rev().find(|w| w.contains(x, y)) {
            let id = window.id as u64 * 8 + 10_000;
            // Each of its buttons lights up by itself: 5 to 7.
            if let Some(button) = window.title_button_at(x, y) {
                return id + 5 + TITLE_BUTTONS.iter().position(|&b| b == button).unwrap_or(0) as u64;
            }
            return match () {
                _ if inside(window.controls(), x, y) => id + 1,
                _ if window.resizable && inside(window.grip(), x, y) => id + 4,
                _ => id,
            };
        }
        0
    }
}

/// The mouse pointer at (x, y): an arrow, or a diagonal double arrow while
/// resizing.
fn draw_cursor(target: &mut Surface, x: i32, y: i32, resizing: bool) {
    if !resizing {
        return cursor::draw(target, x, y);
    }
    // Drawn white, then black on top.
    let p = |dx: i32, dy: i32| ((x + dx) * shape::PX + 8, (y + dy) * shape::PX + 8);
    let strokes = [((-6, -6), (6, 6)), ((-6, -6), (-6, -1)), ((-6, -6), (-1, -6)), ((6, 6), (6, 1)), ((6, 6), (1, 6))];
    for (width, color) in [(4 * shape::PX, WHITE), (shape::PX + 6, BLACK)] {
        for (from, to) in strokes {
            target.line(p(from.0, from.1), p(to.0, to.1), width, color);
        }
    }
}

/// The soft shadow under a window drawn at `rect`, faded by `alpha`: a
/// wide one that makes it float, and a close one that grounds it.
fn draw_window_shadow(frame: &mut Surface, (x, y, w, h): Rect, radius: i32, focused: bool, alpha: u8) {
    let fade = |strength: u32| (strength * alpha as u32 / 255) as u8;
    let dark = palette().dark;
    let covered = (x, y, w, h - radius);
    if focused {
        frame.drop_shadow((x, y + 18, w, h), radius, 44, fade(if dark { 150 } else { 95 }), covered);
        frame.drop_shadow((x, y + 2, w, h), radius, 7, fade(if dark { 90 } else { 50 }), covered);
    } else {
        frame.drop_shadow((x, y + 8, w, h), radius, 26, fade(if dark { 110 } else { 60 }), covered);
        frame.drop_shadow((x, y + 1, w, h), radius, 4, fade(if dark { 70 } else { 36 }), covered);
    }
}

fn draw_window(frame: &mut Surface, glass: &Surface, window: &Window, focused: bool, cursor: (i32, i32)) {
    if window.animating()
        && let Some(picture) = &window.snapshot
    {
        let _time = profile::span(Part::Moving);
        let (rect, alpha) = window.drawn();
        let radius = window.radius() * rect.2 / window.width().max(1);
        if !window.tiled() || window.morph.is_some() {
            draw_window_shadow(frame, rect, radius.max(if window.morph.is_some() { 6 } else { 0 }), focused, alpha);
        }
        frame.blit_scaled(picture, rect, radius, alpha);
        return;
    }
    let radius = window.radius();
    if !window.tiled() {
        let _time = profile::span(Part::Shadows);
        draw_window_shadow(frame, window.rect(), radius, focused, 255);
    }
    let _time = profile::span(Part::Windows);
    draw_window_body(frame, glass, window, (window.x, window.y), radius, focused, cursor);
}

/// A picture of the window as it looks now, with square corners (they're
/// rounded as it's drawn).
fn render_window(glass: &Surface, window: &Window, focused: bool) -> Surface {
    let mut picture = Surface::new(window.width() as usize, window.height() as usize);
    draw_window_body(&mut picture, glass, window, (0, 0), 0, focused, (-1000, -1000));
    picture
}

/// The window itself, with its top-left corner at `at` on `target`: the
/// title bar (frosted glass in the window in front, which lines up with the
/// wallpaper wherever the window is) with its icon, title and buttons, and
/// the app's picture.
#[allow(clippy::too_many_arguments)]
fn draw_window_body(target: &mut Surface, glass: &Surface, window: &Window, (x, y): (i32, i32), radius: i32, focused: bool, cursor: (i32, i32)) {
    let p = palette();
    let (w, h) = (window.width(), window.height());
    // Where things are on the screen, for the glass and the pointer.
    let (dx, dy) = (window.x - x, window.y - y);
    if window.frameless {
        // Its program's picture is all of it, its corners rounded, with
        // the same hairline edge as every window.
        target.blit_round(&window.content, (0, 0), (x, y, w, h), radius, corners::ALL);
        if focused {
            target.see_through((x, y, w, h), p.sidebar, glass, (dx, dy));
        }
        draw_window_edge(target, (x, y, w, h), radius, focused);
        return;
    }
    let title_bar = (x, y, w, TITLE_HEIGHT);
    if focused {
        target.blit_round(glass, (title_bar.0 + dx, title_bar.1 + dy), title_bar, radius, corners::TOP);
    } else {
        target.round_rect(title_bar.0, title_bar.1, title_bar.2, title_bar.3, radius, p.chrome, 255, corners::TOP);
    }
    target.blend_rect(x, y + TITLE_HEIGHT - 1, w, 1, if p.dark { BLACK } else { p.stroke_strong }, if p.dark { 110 } else { 120 });

    // The buttons, in a capsule at the right: thin line drawings of what
    // they do (a dash, a square, a cross), the one pointed at lit, and the
    // close button red under the pointer.
    let capsule @ (bx, by, _, bh) = controls_at((x, y), w);
    if focused {
        target.round_rect(capsule.0, capsule.1, capsule.2, capsule.3, bh / 2, p.hover, if p.dark { 16 } else { 12 }, corners::ALL);
    }
    let pointed = window.title_button_at(cursor.0, cursor.1);
    let px = shape::PX;
    for (index, button) in TITLE_BUTTONS.into_iter().enumerate() {
        let enabled = button != TitleButton::Maximize || window.resizable;
        let cell = (bx + index as i32 * CONTROL_W, by, CONTROL_W, bh);
        let hovered = pointed == Some(button);
        if hovered && button == TitleButton::Close {
            target.round_rect(cell.0 + 2, cell.1 + 2, cell.2 - 4, cell.3 - 4, (bh - 4) / 2, p.close_red, 235, corners::ALL);
        } else if hovered {
            target.round_rect(cell.0 + 2, cell.1 + 2, cell.2 - 4, cell.3 - 4, (bh - 4) / 2, p.hover, if p.dark { 40 } else { 26 }, corners::ALL);
        }
        let ink = match () {
            _ if !enabled => p.stroke_strong,
            _ if hovered && button == TitleButton::Close => WHITE,
            _ if hovered => p.text,
            _ if focused => p.text_secondary,
            _ => p.text_tertiary,
        };
        // In quarter pixels from the cell's centre.
        let (cx, cy) = ((cell.0 + cell.2 / 2) * px, (cell.1 + cell.3 / 2) * px);
        let point = |ox: i32, oy: i32| (cx + ox * px / 4, cy + oy * px / 4);
        let stroke = px * 5 / 4;
        match button {
            TitleButton::Minimize => target.line(point(-18, 0), point(18, 0), stroke, ink),
            TitleButton::Close => {
                target.line(point(-15, -15), point(15, 15), stroke, ink);
                target.line(point(-15, 15), point(15, -15), stroke, ink);
            }
            TitleButton::Maximize => {
                // A square; two overlapping ones on a window that fills the
                // screen, to say it goes back.
                let square = |target: &mut Surface, (ox, oy): (i32, i32), half: i32| {
                    let corners = [(ox - half, oy - half), (ox + half, oy - half), (ox + half, oy + half), (ox - half, oy + half)];
                    for i in 0..4 {
                        let (a, b) = (corners[i], corners[(i + 1) % 4]);
                        target.line(point(a.0, a.1), point(b.0, b.1), stroke, ink);
                    }
                };
                if window.maximized() {
                    square(target, (-3, 4), 12);
                    target.line(point(-6, -14), point(17, -14), stroke, ink);
                    target.line(point(17, -14), point(17, 9), stroke, ink);
                } else {
                    square(target, (0, 0), 16);
                }
            }
        }
    }

    // The app's icon and the title, at the left.
    let left = x + 14;
    let room = (bx - 12 - (left + TITLE_ICON + 9)).max(0) as usize;
    let title = BODY_STRONG.ellipsize(&window.title, room);
    super::icons::draw(target, window.icon, left, y + (TITLE_HEIGHT - TITLE_ICON) / 2, TITLE_ICON);
    let text_color = if focused { p.text } else { p.text_tertiary };
    target.draw_text(left + TITLE_ICON + 9, BODY_STRONG.centered_top(y, TITLE_HEIGHT), &title, BODY_STRONG, text_color, None);

    let (cw, ch) = (window.content.width as i32, window.content.height as i32);
    target.blit_round(&window.content, (0, 0), (x + 1, y + TITLE_HEIGHT, cw, ch), (radius - 1).max(0), corners::BOTTOM);
    // An app's sidebar is glass in the window in front, as its title bar is.
    if focused {
        target.see_through((x + 1, y + TITLE_HEIGHT, cw, ch), p.sidebar, glass, (dx, dy));
    }
    draw_window_edge(target, (x, y, w, h), radius, focused);
}

/// A window's edge: a hairline, a little lighter along the top in dark
/// mode, like the rim of a pane of glass.
fn draw_window_edge(target: &mut Surface, (x, y, w, h): Rect, radius: i32, focused: bool) {
    if palette().dark {
        target.round_outline(x, y, w, h, radius, BLACK, 140);
        target.round_outline(x + 1, y + 1, w - 2, h - 2, (radius - 1).max(0), WHITE, if focused { 30 } else { 16 });
    } else {
        target.round_outline(x, y, w, h, radius, BLACK, if focused { 44 } else { 30 });
    }
}

/// The most separate areas drawn in one frame; past that they're drawn as
/// one.
const MAX_DAMAGE: usize = 6;

/// Adds `rect` to the changed `areas`: put together with any area it
/// touches, or that the two would hardly outgrow (one area a little bigger
/// costs less to draw than two), and all put together if there get to be
/// too many.
fn add_damage(areas: &mut Vec<Rect>, mut rect: Rect) {
    let size = |r: Rect| r.2 as i64 * r.3 as i64;
    let mut i = 0;
    while i < areas.len() {
        let together = union(areas[i], rect);
        if overlap(grow(areas[i], 8), rect) || size(together) <= (size(areas[i]) + size(rect)) * 5 / 4 {
            rect = together;
            areas.swap_remove(i);
            // Grown, it may touch ones already passed.
            i = 0;
        } else {
            i += 1;
        }
    }
    areas.push(rect);
    if areas.len() > MAX_DAMAGE {
        let all = areas.iter().fold((0, 0, 0, 0), |all, &area| union(all, area));
        areas.clear();
        areas.push(all);
    }
}

/// The capsule holding the buttons of a window `width` wide whose top-left
/// corner is at `at`.
fn controls_at((x, y): (i32, i32), width: i32) -> Rect {
    let w = 3 * CONTROL_W;
    (x + width - CONTROL_RIGHT - w, y + (TITLE_HEIGHT - CONTROL_H) / 2, w, CONTROL_H)
}

/// "45 min", "2 h 5 min".
fn duration(minutes: u64) -> String {
    match minutes {
        0..=59 => format!("{minutes} min"),
        _ if minutes % 60 == 0 => format!("{} h", minutes / 60),
        _ => format!("{} h {} min", minutes / 60, minutes % 60),
    }
}

/// The symbol for the volume: muted, or with one to three waves.
fn volume_symbol(volume: u8) -> Symbol {
    Symbol::Speaker(match volume {
        0 => 0,
        1..=33 => 1,
        34..=66 => 2,
        _ => 3,
    })
}

/// Starts a program from the boot drive, in the background. Returns
/// whether it started.
fn start_program(name: &str) -> bool {
    let cwd = if fs::mounts().iter().any(|m| m.name == "data") { "/data" } else { "/" };
    let started = process::find(name)
        .ok_or("it isn't on the boot drive")
        .and_then(|program| process::spawn(name, process::module_file(program), "", cwd));
    match started {
        Ok(id) => {
            scheduler::detach(id);
            true
        }
        Err(problem) => {
            console::warn(format_args!("Couldn't start {name}: {problem}."));
            false
        }
    }
}

/// How long switching looks (dark and light, wallpapers) takes to fade.
const FADE_MS: u64 = 260;
/// How long the lock screen takes to fade away on signing in, and in on
/// locking.
const UNLOCK_FADE_MS: u64 = 420;
const LOCK_FADE_MS: u64 = 300;

/// The screen as it was, fading away over what's there now, from `started`
/// (in ticks) for `ms` milliseconds: switching looks, signing in, locking.
struct Fade {
    from: Surface,
    started: u64,
    ms: u64,
}

impl Fade {
    /// How much of the old screen still shows, in 256ths: easing out.
    fn amount(&self) -> u32 {
        let elapsed = (interrupts::ticks().saturating_sub(self.started) * 1000 / interrupts::TIMER_HZ).min(self.ms);
        let left = (self.ms - elapsed) * 256 / self.ms;
        (left * left / 256) as u32
    }

    fn over(&self) -> bool {
        self.amount() == 0
    }
}

/// The desktop's thread: follows the mouse and keyboard, keeps the windows
/// up to date, and redraws whenever something changed.
pub fn run(desktop: usize) {
    let mut desktop = unsafe { Box::from_raw(desktop as *mut Desktop) };
    crate::audio::startup();
    let mut asleep = false;
    // Frames since anything moved.
    let mut still = 0;
    loop {
        // Going to sleep: the screen locks (it's what waking shows); asleep,
        // nothing's drawn.
        if crate::sleep::take_lock() && desktop.lock.is_none() {
            desktop.lock_now();
        }
        if crate::sleep::asleep() {
            asleep = true;
            gpu::screen::end(&mut desktop.by_gpu, &mut desktop.screen, "Genesis went to sleep");
            scheduler::sleep(100);
            continue;
        }
        if core::mem::take(&mut asleep) {
            desktop.damage_all();
        }
        // (Whatever comes from here on rings for the next round.)
        BELL.answer();
        let stirred = STIRRED.swap(false, SeqCst);
        if gpu::screen::serve(&mut desktop.by_gpu, &mut desktop.screen) {
            desktop.damage_all();
        }
        if settings::take_changed() {
            desktop.apply_settings();
        }
        desktop.collect_prepared();
        desktop.handle_mouse();
        desktop.handle_keys();
        desktop.refresh();
        desktop.route_keyboard();
        let changed = core::mem::take(&mut desktop.damage);
        desktop.animate();
        let moving = !desktop.damage.is_empty() && !desktop.dark;
        changed.into_iter().for_each(|area| desktop.damage(area));
        // A new picture of a program's (a video player's, say), the
        // terminal's words or the clock are shown, and that's all: only what
        // moves, or may start to, goes on. (With the screen off, nothing is
        // drawn: all of it is as it comes back.)
        if desktop.dark {
            desktop.damage.clear();
        }
        still = if moving || (stirred && !desktop.dark) { 0 } else { still + 1 };
        if !desktop.damage.is_empty() {
            // Only what changed is drawn, and only that is copied out (with
            // the pointer, if it's there). Glass shows what's behind it, so
            // any glass touched is drawn whole.
            let areas = desktop.take_damage();
            if !areas.is_empty() {
                desktop.cursor_moved = false;
                let mut pixels = 0;
                for area in areas {
                    desktop.compose(area);
                    let _time = profile::span(Part::Present);
                    desktop.present(area);
                    pixels += (area.2 * area.3) as u64;
                }
                profile::end_frame(pixels);
            }
            desktop.show_cursor();
        } else if desktop.cursor_moved {
            desktop.cursor_moved = false;
            desktop.show_cursor();
        }
        if gpu::screen::show(&mut desktop.by_gpu, &mut desktop.screen) {
            desktop.damage_all();
            still = 0;
        }
        if still < STILL_FRAMES {
            scheduler::sleep(FRAME_MS);
            continue;
        }
        let since = interrupts::ticks();
        BELL.wait(STILL_MS);
        // (However often it rings, as a program that draws all the time in a
        // window nobody sees makes it, there's this much between frames.)
        let least = if desktop.dark { DARK_MS } else { FRAME_MS };
        let waited = (interrupts::ticks() - since) * 1000 / interrupts::TIMER_HZ;
        if waited < least {
            scheduler::sleep(least - waited);
        }
    }
}
