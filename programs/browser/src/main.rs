//! Browser: reads web pages, over HTTPS (Genesis's own TLS 1.3) or HTTP, in
//! tabs.
//!
//! Pages are laid out from their own style sheets (or, without any, the way
//! a reader view shows them), with their pictures and forms; their scripts
//! run on Genesis's own JavaScript engine (see genesis_web::script).
//!
//! Loading never makes the window wait: requests go to the loader's worker
//! threads (see `loader`), up to six at a time to each server over
//! connections that are kept open, through an HTTP cache in memory and on
//! disk. A page is shown as soon as its first part is in (once the style
//! sheets found so far have come), then filled in as the rest arrives;
//! its style sheets and scripts are fetched all at once, its pictures in
//! parallel. Each tab loads on its own, with a spinner in its tab and a
//! bar under the toolbar; Esc or the Stop button stops it. Scripts'
//! requests are answered later, through the event loop (see `scriptnet`),
//! and WebSockets work. Files that aren't pages are saved in
//! /data/Downloads as they come (see `downloads`; Ctrl+Shift+Y lists them).
//!
//! Like other browsers: Ctrl+click opens a link in a new tab, Ctrl+F finds
//! words on the page, the star (or Ctrl+D) bookmarks it, Ctrl+H shows the
//! history, Ctrl+J what the page's scripts logged. Bookmarks and history
//! are kept in /data/Browser (see `saved`).
//!
//!   browser                  a new tab
//!   browser example.com      opens an address

#![no_std]
#![no_main]

extern crate alloc;

mod downloads;
mod loader;
mod player;
mod random;
mod saved;
mod scriptnet;
mod states;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use genesis::gui::{Color, fonts, keys};
use genesis::ui::{Rect, Style, TextField, Ui};
use genesis::{Event, Window};
use genesis_image::Image;
use genesis_web::boxes;
use genesis_web::cache::Mode;
use genesis_web::cookies::{self, Context, Jar};
use genesis_web::css::{self, Env, Sheet, Styles};
use genesis_web::dom;
use genesis_web::form;
use genesis_web::html::{self, Block, Control, Document, Field, Kind, Run};
use genesis_web::http::Response;
use genesis_web::layout::{self, Decoration, Page, Role, Shown};
use genesis_web::measure::{FontSpec, Measure, TextMeasure};
use genesis_web::network::decode_text;
use genesis_web::script::{self, Scripts};
use genesis_web::url::{self, Url};
use genesis_web::youtube;
use loader::{Inbox, Job, JobId, Loader};
use saved::{Entry, Saved};
use scriptnet::ScriptNet;

genesis::entry!(main);

/// The strip of tabs, the toolbar under it, and the status bar.
const TABS: i32 = 40;
const TOOLBAR: i32 = 52;
const TOP: i32 = TABS + TOOLBAR;
const STATUS_BAR: i32 = 28;
const SCROLLBAR: i32 = 12;
/// The most tabs open at once.
const MAX_TABS: usize = 12;

// Control ids. A form's fields are `FIELD` and up.
const BACK: u32 = 1;
const FORWARD: u32 = 2;
const RELOAD: u32 = 3;
const ADDRESS: u32 = 4;
const GO: u32 = 5;
const PAGE: u32 = 6;
const STAR: u32 = 7;
const FIND_FIELD: u32 = 8;
const FIND_PREVIOUS: u32 = 9;
const FIND_NEXT: u32 = 10;
const FIND_CLOSE: u32 = 11;
const READER: u32 = 12;
const FIELD: u32 = 1000;

/// Browser's own pages (the history, the bookmarks) are at addresses like
/// genesis://history.
const INTERNAL: &str = "genesis";
/// The most bookmarks and recent pages the new tab page lists.
const NEW_TAB_BOOKMARKS: usize = 12;
const NEW_TAB_RECENT: usize = 8;

/// The most style sheets fetched for one page (with those they bring in),
/// the biggest, and the most text they may come to together (sheets past
/// that are left out). Sites split their CSS finely: MDN links 18 sheets.
const MAX_SHEETS: usize = 48;
const MAX_SHEET_SIZE: usize = 2 << 20;
const MAX_SHEETS_TOTAL: usize = 8 << 20;
/// The biggest page read (a bigger one shows as far as this).
const MAX_PAGE: usize = 16 << 20;

/// The most pictures fetched for one page, and the widest kept (bigger
/// ones are shrunk as they arrive).
const MAX_PICTURES: usize = 200;
const MAX_PICTURE_WIDTH: usize = 1400;

/// A page is first shown once this much of it is in (or all of it), and
/// again each time twice as much is; no more often than every
/// `PARTIAL_EVERY_MS`.
const PARTIAL_FIRST: usize = 16 * 1024;
const PARTIAL_EVERY_MS: u64 = 250;
/// The most times a page is shown before all of it is in (each showing
/// reads and lays out what's come so far again).
const MAX_PARTIALS: u8 = 3;
/// What a showing before all of it is in reads at most: plenty to fill the
/// window, and it keeps those showings quick on a big page (the whole of
/// it is read once it's all in).
const PARTIAL_MOST: usize = 256 * 1024;
/// How long (after the page's head came, or all of it) showing it waits
/// for the style sheets found so far; and how long, once all of it is in,
/// running its scripts waits for theirs.
const SHEETS_WAIT_MS: u64 = 3_000;
const SCRIPTS_WAIT_MS: u64 = 30_000;
/// Laying the page out again for pictures as they arrive happens at most
/// this often.
const PICTURE_LAYOUT_MS: u64 = 200;
/// Job priorities: the page, then its style sheets and scripts, then its
/// pictures.
const PAGE_FIRST: u8 = 0;
const SHEETS_NEXT: u8 = 1;
const SCRIPTS_NEXT: u8 = 2;
const PICTURES_LAST: u8 = 3;

/// How far a picture on the page has got.
enum Slot {
    Waiting,
    Loaded(Image),
    Failed,
}

/// The page a new tab shows (and "start" in the address bar): this, then
/// the bookmarks and pages visited lately, then `NEW_TAB_REST`.
const NEW_TAB_TOP: &str = r#"<title>New tab</title>
<h1>New tab</h1>
<form action="https://lite.duckduckgo.com/lite/"><input type=search name=q placeholder="Search the web"><input type=submit value="Search"></form>
<p>Or type an address in the bar above. Pages come in over HTTPS, through Genesis's own TLS 1.3, which checks each site's certificates.</p>"#;

const NEW_TAB_REST: &str = r#"<h3>Search a site</h3>
<form action="https://en.wikipedia.org/w/index.php"><input name=search placeholder="Search Wikipedia"><input type=submit value="Wikipedia"></form>
<form action="https://www.youtube.com/results"><input name=search_query placeholder="Search YouTube"><input type=submit value="YouTube"></form>
<h3>Sites to try</h3>
<p>Pages are laid out from their own style sheets, and their scripts run on Genesis's own JavaScript engine, though big sites' scripts mostly need more than it has yet.</p>
<ul>
<li><a href="https://en.wikipedia.org/wiki/Special:Random">Wikipedia: a random article</a></li>
<li><a href="https://lite.cnn.com/">CNN, text only</a></li>
<li><a href="https://text.npr.org/">NPR, text only</a></li>
<li><a href="https://news.ycombinator.com/">Hacker News</a></li>
<li><a href="https://www.youtube.com/results?search_query=lofi+music">YouTube</a>: its videos' pictures and pages (videos don't play yet)</li>
<li><a href="https://example.com/">example.com</a></li>
</ul>
<h3>Keys</h3>
<ul>
<li>Ctrl+T opens a new tab, Ctrl+W closes this one, Ctrl+Tab goes to the next (Ctrl+Shift+Tab, the one before). Ctrl+click a link to open it in a new tab.</li>
<li>Ctrl+L goes to the address bar; Enter opens what's typed there. Words search the web; yt and some words search YouTube. As you type, it suggests bookmarks and pages you've visited: pick one with the arrow keys or the mouse.</li>
<li>Ctrl+F finds words on the page: Enter goes to the next, Shift+Enter the one before, Esc stops.</li>
<li>Ctrl+D (or the star) bookmarks the page; Ctrl+H shows the pages you've visited. Sites' cookies (which keep you signed in) are at <a href="genesis://cookies">genesis://cookies</a>.</li>
<li>Alt+Left and Alt+Right go back and forward; Ctrl+R loads the page again; Esc (or Stop) stops loading.</li>
<li>Ctrl+J shows what the page's scripts logged, and their errors. Ctrl+Shift+Y lists downloads.</li>
<li>Page Up, Page Down, Space and the arrow keys scroll.</li>
</ul>
<p>Files that aren't pages (a PDF, say) are saved in the Downloads folder as they come; open them from Files.</p>"#;

/// How going somewhere changes the tab's history (once the page shows).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum History {
    /// A new page: the one shown goes on the Back list.
    New,
    Back,
    Forward,
    /// The same page again (asking whether it changed).
    Reload,
    /// A tab's first page: nothing goes on the Back list.
    First,
}

/// What a tab is to load: an address (none for a new tab), a form's
/// answers to send there (a POST), and the page whose link or form asked
/// for it (`None` when typed, or going back): another site's page doesn't
/// get the cookies a site keeps for itself (SameSite).
struct Request {
    url: Option<Url>,
    form: Option<String>,
    from: Option<Url>,
    history: History,
}

/// What a job the window's thread is waiting on is for.
enum Route {
    /// The page a tab is loading.
    Page,
    /// A style sheet (by address), or one it brings in (the sheet's, and
    /// its own).
    Sheet(String),
    Import(String, String),
    /// A script the page links to.
    Script(String),
    /// A picture (by address).
    Picture(String),
    /// A page that turned out to be a file to keep.
    Download,
    /// A media element's resource (`<video src>`), for the page's media.
    Media { element: genesis_media::ElementId, generation: u32 },
}

/// A style sheet being fetched for a page: its address, the sheet once
/// read (or that it couldn't be), and those it brings in.
struct SheetLoad {
    url: String,
    sheet: Option<Sheet>,
    failed: bool,
    imports: Vec<ImportLoad>,
}

struct ImportLoad {
    url: String,
    sheet: Option<Sheet>,
    done: bool,
}

impl SheetLoad {
    fn done(&self) -> bool {
        (self.sheet.is_some() || self.failed) && self.imports.iter().all(|i| i.done)
    }
}

/// A script a page links to, being fetched: its address, and its text once
/// it's come (`Some(None)` if it couldn't be fetched).
struct ScriptLoad {
    url: String,
    text: Option<Option<String>>,
}

/// A page being loaded.
struct Load {
    request: Request,
    /// Where it's being fetched from now (after any redirects), and the job.
    url: Url,
    job: Option<JobId>,
    redirects: usize,
    cross_site: bool,
    /// The answer: status, headers, body so far, its length if the server
    /// said, and whether it's all in.
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    total: Option<u64>,
    complete: bool,
    /// When the head came, and how much there was at the last showing (and
    /// when).
    head_at: Option<u64>,
    shown_len: usize,
    shown_at: u64,
    partials: u8,
    /// The part in so far, read, waiting to be shown once its style sheets
    /// come.
    preview: Option<dom::Tree>,
    /// All of it, read, waiting for its style sheets and scripts (since
    /// when).
    whole: Option<(dom::Tree, u64)>,
    sheets: Vec<SheetLoad>,
    /// How much style sheet text has come (up to `MAX_SHEETS_TOTAL`).
    sheet_bytes: usize,
    scripts: Vec<ScriptLoad>,
    /// The page shown is this one now (rather than the one before).
    committed: bool,
    /// It came from the cache.
    cached: bool,
    /// When it started (cycles), and what happened when, for the timing
    /// line in the terminal (and serial log).
    started: u64,
    marks: Vec<String>,
}

impl Load {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn content_type(&self) -> String {
        self.header("content-type").unwrap_or("text/html").split(';').next().unwrap_or("").trim().to_ascii_lowercase()
    }

    fn is_html(&self) -> bool {
        let kind = self.content_type();
        kind.contains("html") || kind.contains("xml")
    }

    fn sheets_done(&self) -> bool {
        self.sheets.iter().all(SheetLoad::done)
    }

    fn scripts_done(&self) -> bool {
        self.scripts.iter().all(|s| s.text.is_some())
    }

    /// Notes when something happened (ms since the load started, by the
    /// cycle counter at 2688 MHz).
    fn mark(&mut self, what: &str) {
        let at = genesis::cycles().saturating_sub(self.started) / 2_688_000;
        self.marks.push(format!("{what} {at}"));
    }

    /// How far along it is (for the bar under the toolbar), if that can be
    /// told.
    fn fraction(&self) -> Option<f32> {
        let total = self.total.filter(|&t| t > 0)?;
        Some((self.body.len() as f32 / total as f32).min(1.0))
    }
}

/// How long a page took: when it started (cycles, uptime), when it showed
/// whole, and whether the time its pictures took has been told.
#[derive(Default)]
struct Timings {
    started: Option<(u64, u64)>,
    shown: Option<(u64, u64)>,
    reported: bool,
}

/// A tab: its page, and how it got there.
struct Tab {
    /// Its own number (jobs are routed to it by this).
    uid: u64,
    /// Where the page shown came from (`None` for a new tab).
    url: Option<Url>,
    document: Document,
    page: Page,
    /// The width `page` was laid out for.
    laid_out: i32,
    /// How far down the page is shown, and how far it's going: scrolling
    /// glides there (see `glide`) rather than jumping.
    scroll: i32,
    aim: i32,
    back: Vec<Option<Url>>,
    forward: Vec<Option<Url>>,
    /// Where to go once the main loop gets to it, and the page being
    /// loaded meanwhile.
    pending: Option<Request>,
    load: Option<Load>,
    status: String,
    hovered: Option<usize>,
    /// The page's pictures, each at the size it's shown, and those being
    /// fetched (by address).
    pictures: Vec<Slot>,
    scaled: Vec<Option<(i32, i32, Vec<u32>)>>,
    picture_jobs: Vec<(JobId, String)>,
    /// Pictures came since the page was last laid out (and when that was),
    /// and how long its last layout took (ms, by the cycle counter).
    pictures_changed: bool,
    pictures_laid_out: u64,
    layout_ms: u64,
    /// What's typed in the page's boxes, by field (`None` for fields that
    /// aren't boxes).
    boxes: Vec<Option<TextField>>,
    /// The page's scripts (if it has some), when they started (uptime, in
    /// milliseconds), and when their next timer is due (from then).
    scripts: Option<Scripts>,
    opened: u64,
    next_timer: Option<f64>,
    /// The cookies, which the page's scripts share.
    jar: Option<Rc<RefCell<Jar>>>,
    /// The page's style sheets that were fetched (by their `<link>`), and
    /// what its media queries see: the page's size, and dark or light.
    sheets: Vec<(dom::NodeId, Sheet)>,
    env: Env,
    /// A page with style sheets is laid out as boxes, from its tree (kept
    /// here, unless its scripts have it) and styles; or, if the reader
    /// asked, shown as a reader view.
    tree: Option<dom::Tree>,
    styles: Option<Styles>,
    reader: bool,
    timings: Timings,
    /// Its page was laid out with Genesis's fonts (so it's drawn with them;
    /// otherwise in the desktop's faces).
    text: bool,
    /// The page's `<video>`s and `<audio>`s being played, and the fetches
    /// of their resources.
    players: player::Players,
    media_jobs: Vec<(genesis_media::ElementId, JobId)>,
    /// A YouTube page is shown as served (its own scripts and layout)
    /// rather than read from its data: Alt+R on it asks for that.
    youtube_as_served: bool,
}

/// Finding words on the page (Ctrl+F).
struct Find {
    open: bool,
    field: TextField,
    /// Each place the words are: (piece of the page, start and end in its
    /// text). And the one gone to.
    matches: Vec<(usize, usize, usize)>,
    current: usize,
    /// What `matches` were found for: the words, the tab, and its layout
    /// (the width it was laid out for, and how many pieces it has).
    found_for: Option<(String, usize, i32, usize)>,
}

/// The network as the window's thread sees it: the loader, where its
/// answers for tabs come, and what each job is for.
struct Net {
    loader: Loader,
    inbox: Arc<Inbox>,
    routes: BTreeMap<JobId, (u64, Route)>,
}

impl Net {
    fn submit(&mut self, job: Job, tab: u64, route: Route) -> JobId {
        let id = self.loader.submit(job, &self.inbox);
        self.routes.insert(id, (tab, route));
        id
    }

    fn cancel(&mut self, id: JobId) {
        self.loader.cancel(id);
        self.routes.remove(&id);
    }

    /// Stops jobs tab `uid` is waiting for that `which` picks (never
    /// downloads, which go on by themselves).
    fn cancel_where(&mut self, uid: u64, which: impl Fn(&Route) -> bool) {
        let ids: Vec<JobId> = self.routes.iter().filter(|(_, (tab, route))| *tab == uid && !matches!(route, Route::Download) && which(route)).map(|(id, _)| *id).collect();
        for id in ids {
            self.cancel(id);
        }
    }

    /// Stops all a tab is waiting for (but downloads).
    fn cancel_tab(&mut self, uid: u64) {
        self.cancel_where(uid, |_| true);
    }

    /// Stops a tab's pictures.
    fn cancel_pictures(&mut self, uid: u64) {
        self.cancel_where(uid, |route| matches!(route, Route::Picture(_)));
    }

    /// Stops what a tab's page load is waiting for (but its pictures).
    fn cancel_load(&mut self, uid: u64) {
        self.cancel_where(uid, |route| !matches!(route, Route::Picture(_)));
    }
}

struct Browser {
    ui: Ui,
    address: TextField,
    tabs: Vec<Tab>,
    current: usize,
    next_uid: u64,
    title: String,
    mouse: (i32, i32),
    /// Where each tab is in the strip, and its close button; and the button
    /// for a new one.
    tab_rects: Vec<(Rect, Rect)>,
    new_tab: Rect,
    saved: Saved,
    net: Net,
    downloads: downloads::Downloads,
    /// Pages to suggest under the address bar while typing in it, the one
    /// picked with the arrow keys, and where each is drawn.
    typing: bool,
    suggestions: Vec<Entry>,
    picked: Option<usize>,
    suggestion_rects: Vec<Rect>,
    find: Find,
    /// What's drawn over the page (the find bar, the suggestions): clicks
    /// there aren't the page's.
    overlays: Vec<Rect>,
    /// Drawing changed something that should show at once.
    redraw: bool,
    /// What genesis://console shows: the page it's for, and what its
    /// scripts logged (`None` if it has none).
    console: (String, Option<Vec<String>>),
    /// How long drawing took (Ctrl+Shift+P prints it).
    timing: Timing,
    /// When the window was last drawn (uptime), and the cache's list last
    /// saved.
    drawn_at: u64,
    cache_saved_at: u64,
    /// Genesis's fonts, to lay out and draw pages' text with (any size,
    /// any script), read the first time a page needs them; and whether
    /// they've been looked for.
    text: Option<Rc<TextMeasure>>,
    text_read: bool,
}

/// Where Genesis's fonts are.
const FONTS: &str = "/boot/genesis/fonts";

/// How long the window took to draw since last asked: every frame, the
/// part of it spent laying the page out, and the part handing the picture
/// to the desktop; all in cycles of the processor's counter, whose speed
/// is worked out against the clock since the browser started.
struct Timing {
    since: (u64, u64),
    frames: u64,
    total: u64,
    longest: u64,
    layouts: u64,
    layout: u64,
    present: u64,
}

impl Timing {
    fn new() -> Timing {
        Timing { since: (genesis::cycles(), genesis::uptime_ms()), frames: 0, total: 0, longest: 0, layouts: 0, layout: 0, present: 0 }
    }

    /// What it says, and starts again.
    fn report(&mut self) -> String {
        let (cycles, ms) = (genesis::cycles() - self.since.0, (genesis::uptime_ms() - self.since.1).max(1));
        // Cycles in a microsecond.
        let per_micro = (cycles / ms / 1000).max(1);
        let ms = |cycles: u64| {
            let micros = cycles / per_micro;
            format!("{}.{:02} ms", micros / 1000, micros % 1000 / 10)
        };
        let frames = self.frames.max(1);
        let text = format!(
            "{} frames, {} on average, longest {}; {} spent handing them to the desktop; {} layouts, {} on average",
            self.frames,
            ms(self.total / frames),
            ms(self.longest),
            ms(self.present / frames),
            self.layouts,
            ms(self.layout / self.layouts.max(1)),
        );
        let since = self.since;
        *self = Timing::new();
        self.since = since;
        text
    }
}

/// How long since `since` (cycles, uptime): in milliseconds by the clock,
/// and by the processor's counter at the Victus's 2688 MHz (in QEMU the
/// clock runs slow, so the counter tells real time there).
fn elapsed(since: (u64, u64)) -> (u64, u64) {
    (genesis::uptime_ms().saturating_sub(since.1), genesis::cycles().saturating_sub(since.0) / 2_688_000)
}

fn seconds_text(ms: u64) -> String {
    format!("{}.{} s", ms / 1000, ms % 1000 / 100)
}

fn main() {
    let window = match Window::new("Browser", 1100, 760) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("browser: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.set_resizable(560, 380);
    let mut browser = Browser {
        ui: Ui::new(window),
        address: TextField::new("Search, or type an address"),
        tabs: Vec::new(),
        current: 0,
        next_uid: 1,
        title: String::new(),
        mouse: (-1, -1),
        tab_rects: Vec::new(),
        new_tab: Rect::new(0, 0, 0, 0),
        saved: Saved::load(),
        net: Net { loader: Loader::start(), inbox: Inbox::new(), routes: BTreeMap::new() },
        downloads: downloads::Downloads::default(),
        typing: false,
        suggestions: Vec::new(),
        picked: None,
        suggestion_rects: Vec::new(),
        find: Find { open: false, field: TextField::new("Find on the page"), matches: Vec::new(), current: 0, found_for: None },
        overlays: Vec::new(),
        redraw: false,
        console: (String::new(), None),
        timing: Timing::new(),
        drawn_at: 0,
        cache_saved_at: genesis::uptime_ms(),
        text: None,
        text_read: false,
    };
    let typed = genesis::args().trim();
    browser.open_tab(if typed.is_empty() { None } else { typed_target(typed) });
    browser.draw();
    // An event taken in while gathering pointer movements, still to handle.
    let mut waiting: Option<Event> = None;
    let mut last_glide = genesis::uptime_ms();
    loop {
        // Navigations asked for start (without waiting), and what has come
        // from the network is taken in.
        let started = browser.start_pending();
        let changed = browser.pump();
        if started || changed {
            browser.draw();
        }
        // While the page glides, anything is loading, or the page's scripts
        // are waiting for a timer or the network, do that whenever nothing
        // else is happening.
        let gliding = browser.tab().scroll != browser.tab().aim;
        let busy = gliding || browser.busy();
        let event = match waiting.take() {
            Some(event) => event,
            None if !busy => browser.ui.next_event(),
            None => match browser.ui.poll_event() {
                Some(event) => event,
                None => {
                    let now = genesis::uptime_ms();
                    if gliding {
                        browser.tab().glide(now.saturating_sub(last_glide).clamp(1, 50));
                        last_glide = now;
                        browser.draw();
                        genesis::sleep(6);
                        continue;
                    }
                    let current = browser.current;
                    let moved = browser.media();
                    if browser.tabs[current].run_timers() || moved {
                        browser.draw();
                    } else if browser.tabs.iter().any(Tab::loading) && now.saturating_sub(browser.drawn_at) >= 100 {
                        // (The spinner turns.)
                        browser.draw();
                    } else if browser.working() {
                        genesis::sleep(8);
                    } else {
                        // Only a timer of the page's to wait for: nothing
                        // needs looking at before that but an event.
                        let until = browser.tab().until_timer();
                        waiting = browser.ui.wait_event(until);
                    }
                    continue;
                }
            },
        };
        if event == Event::Close {
            break;
        }
        // Pointer movements and scrolling come many at a time (a touchpad
        // sends about a hundred a second): all those waiting are taken in
        // before drawing once, or drawing each would fall behind and the
        // page lag the pointer. Anything else (a click, a key) still gets a
        // drawing of its own, as the toolbar acts on it while drawing.
        if matches!(event, Event::MouseMove { .. } | Event::Scroll(_)) {
            let before = browser.pointer_state();
            browser.handle(event);
            while let Some(next) = browser.ui.poll_event() {
                if matches!(next, Event::MouseMove { .. } | Event::Scroll(_)) {
                    browser.handle(next);
                } else {
                    waiting = Some(next);
                    break;
                }
            }
            // Over the page, moving matters only onto or off a link (or the
            // page); scrolling is drawn as the page glides.
            let after = browser.pointer_state();
            if after != before || !after.1 {
                browser.draw();
            }
            if !gliding {
                last_glide = genesis::uptime_ms();
            }
            continue;
        }
        browser.handle(event);
        browser.draw();
    }
    browser.net.loader.save_cache_index();
}

/// A document saying something went wrong.
fn message(title: &str, lines: &[String]) -> Document {
    let run = |text: &str| Run { text: text.to_string(), ..Run::default() };
    let mut blocks = vec![Block { kind: Kind::Heading(2), runs: vec![run(title)], ..Block::default() }];
    blocks.extend(lines.iter().map(|line| Block { kind: Kind::Paragraph, runs: vec![run(line)], ..Block::default() }));
    Document { title: title.to_string(), blocks, ..Document::default() }
}

/// What to show for a page with nothing to read: one its scripts put
/// together, which they couldn't do here.
fn made_by_scripts(url: &Url, page: Document) -> Document {
    let title = if page.title.is_empty() { url.host().to_string() } else { page.title.clone() };
    let mut lines = Vec::new();
    lines.extend(page.description.clone());
    lines.push(String::from(
        "This page is put together by its scripts, which need more than Browser's JavaScript has yet, so there's nothing on it to read here. Ctrl+J shows what went wrong.",
    ));
    lines.push(String::from("Sites made of text read best: try searching for a text version, or another site on the same subject."));
    let mut document = message(&title, &lines);
    document.title = title;
    document
}

/// Runs a page's scripts (with the texts of those it links to, fetched
/// already), with Genesis's clock, the cookies, the network for their
/// requests (answered later: see `scriptnet`), and the page's style
/// sheets for what they measure.
#[allow(clippy::too_many_arguments)]
fn start_scripts(tree: dom::Tree, url: &Url, jar: &Rc<RefCell<Jar>>, loader: &Loader, fetched: &[ScriptLoad], sheets: &[(dom::NodeId, Sheet)], env: Env, pictures: &[(String, usize, usize)], measure: Option<Rc<dyn Measure>>) -> Scripts {
    let mut scripts = Scripts::new(tree, &url.to_string());
    // (What they measure is laid out as the page is: text in Genesis's
    // fonts if the browser has them.)
    if let Some(measure) = measure {
        scripts.set_measure(measure);
    }
    // (So what they measure is laid out with the page's style sheets, and
    // the pictures that came while it loaded at their sizes.)
    scripts.set_style_sheets(sheets, env);
    for (source, width, height) in pictures {
        scripts.picture_size(source, *width, *height);
    }
    scripts.share_jar(jar.clone());
    let net = Rc::new(RefCell::new(ScriptNet::new(loader.clone(), jar.clone(), url.clone())));
    scripts.set_network(Box::new(move |outgoing| net.borrow_mut().drive(outgoing)));
    scripts.interp.clock = Box::new(|| genesis::clock() as f64 * 1000.0);
    // (Waiting is for `await`ing a timer, or an answer from the network.)
    scripts.interp.wait = Box::new(|ms| genesis::sleep(ms as u64));
    scripts.interp.random ^= genesis::uptime_ms().wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    // ES modules: what a module imports (and `import()` later) is fetched
    // when the engine asks, through the network workers and the cache,
    // while the script waits.
    // (`crypto`'s random values: the processor's generator.)
    scripts.set_random(Box::new(|bytes: &mut [u8]| {
        for chunk in bytes.chunks_mut(8) {
            let value = random::next().to_le_bytes();
            chunk.copy_from_slice(&value[..chunk.len()]);
        }
    }));
    let modules = loader.clone();
    scripts.interp.module_loader = Some(Box::new(move |specifier: &str, referrer: &str| fetch_module(&modules, specifier, referrer)));
    scripts.run_page(&mut |address| fetched.iter().find(|s| s.url == address).and_then(|s| s.text.clone().flatten()));
    scripts
}

/// An ES module's address and text, for the engine: `specifier` taken
/// relative to the module importing it (`referrer`), fetched through the
/// network workers (and the cache) and waited for, up to 20 seconds.
fn fetch_module(loader: &Loader, specifier: &str, referrer: &str) -> Result<(String, String), String> {
    let url = Url::parse(referrer)
        .and_then(|base| base.join(specifier))
        .or_else(|| Url::parse(specifier))
        .ok_or_else(|| format!("can't find module {specifier}"))?
        .to_string();
    let inbox = Inbox::new();
    let job = loader.submit(Job::get(&url, loader::Kind::Whole { limit: genesis_web::script::MAX_SCRIPT_SIZE }, 0), &inbox);
    let until = genesis::uptime_ms() + 20_000;
    let mut status = 0;
    while genesis::uptime_ms() < until {
        for (id, event) in inbox.take() {
            if id != job {
                continue;
            }
            match event {
                loader::Event::Head { status: code, .. } => status = code,
                loader::Event::Done(Some(body)) if (200..300).contains(&status) => {
                    let text = String::from_utf8(body).map_err(|_| format!("module {url} isn't text"))?;
                    return Ok((url, text));
                }
                loader::Event::Done(_) => return Err(format!("couldn't load module {url} (status {status})")),
                loader::Event::Failed(why) => return Err(format!("couldn't load module {url}: {why}")),
                _ => {}
            }
        }
        genesis::sleep(2);
    }
    loader.cancel(job);
    Err(format!("module {url} took too long to load"))
}

/// A page's tree as a document to show, in the styles its style sheets
/// give it: all of it, with the styles for laying it out as boxes, if it
/// has style sheets (and a reader view isn't wanted); or as a reader view
/// shows it.
fn render(tree: &dom::Tree, sheets: &[(dom::NodeId, Sheet)], env: &Env, reader: bool) -> (Document, Option<Styles>) {
    let styles = css::compute(tree, sheets, env);
    if styles.styled && !reader {
        (html::document_whole(tree, &styles), Some(styles))
    } else {
        (html::document_styled(tree, Some(&styles)), None)
    }
}

/// Lends a loading page's style sheets (those fetched so far) to `f`, in
/// the order the page links them, each by its `<link>` in `tree`; then
/// takes them back.
fn with_sheets<R>(load: &mut Load, tree: &dom::Tree, env: &Env, f: impl FnOnce(&[(dom::NodeId, Sheet)]) -> R) -> R {
    let mut lent = Vec::new();
    let mut from = Vec::new();
    for (node, href) in css::links(tree, env) {
        let Some(address) = load.url.join(&href).map(|u| u.to_string()) else { continue };
        let Some(at) = load.sheets.iter().position(|s| s.url == address) else { continue };
        let sheet = &mut load.sheets[at];
        for (n, import) in sheet.imports.iter_mut().enumerate() {
            if let Some(taken) = import.sheet.take() {
                lent.push((node, taken));
                from.push((at, Some(n)));
            }
        }
        if let Some(taken) = sheet.sheet.take() {
            lent.push((node, taken));
            from.push((at, None));
        }
    }
    let result = f(&lent);
    for ((_, sheet), (at, import)) in lent.into_iter().zip(from) {
        match import {
            Some(n) => load.sheets[at].imports[n].sheet = Some(sheet),
            None => load.sheets[at].sheet = Some(sheet),
        }
    }
    result
}

/// The part of a page come so far that's whole tags: up to its last `>`.
fn whole_tags(body: &[u8]) -> &[u8] {
    match body.iter().rposition(|&b| b == b'>') {
        Some(at) => &body[..=at],
        None => &[],
    }
}

/// Undoes %-escapes (as in a javascript: link), leaving + as it is.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && let Some(hex) = text.get(at + 1..at + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A box to type in, holding a field's words to start with.
fn new_box(field: &Field, secret: bool) -> TextField {
    let mut text = if secret { TextField::secret(&field.hint) } else { TextField::new(&field.hint) };
    text.set_text(&field.value);
    text
}

/// Whether `text` has letters the desktop's own faces don't (they have
/// Latin-1 and common punctuation): it's drawn in Genesis's fonts then.
fn beyond_desktop_faces(text: &str) -> bool {
    text.chars().any(|c| c as u32 > 0xFF && !matches!(c as u32, 0x2010..=0x206F | 0x20AC | 0x20B9 | 0x2122 | 0x2190..=0x2193 | 0x2212 | 0x2713 | 0x0152 | 0x0153 | 0x0160 | 0x0161 | 0x0178 | 0x017D | 0x017E | 0x0192))
}

/// Text in the desktop's size (Noto Sans 14) in Genesis's fonts, cut short
/// with "…" to fit `room`, drawn with its top at `y` centred in `h`.
#[allow(clippy::too_many_arguments)]
fn draw_wide_text(window: &mut Window, measure: &TextMeasure, x: i32, y: i32, h: i32, text: &str, room: i32, color: Color) {
    let spec = FontSpec { size: 14.0, weight: 400, italic: false, mono: false };
    let mut shown = String::from(text);
    if measure.width(&shown, &spec) > room as f32 {
        let dots = measure.width("…", &spec);
        while !shown.is_empty() && measure.width(&shown, &spec) + dots > room as f32 {
            shown.pop();
        }
        shown.push('…');
    }
    let m = measure.metrics(&spec);
    let baseline = y as f32 + (h as f32 - m.ascent - m.descent) / 2.0 + m.ascent;
    measure.draw(&shown, &spec, x * 64, (baseline * 64.0) as i32, |px, py, c| window.blend_pixel(px, py, color, c));
}

/// `text` made safe to put in HTML.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The address of one of Browser's own pages: `name` ("history"), and what
/// to do there ("clear", say).
fn internal(name: &str, action: &str) -> Url {
    Url { scheme: String::from(INTERNAL), authority: String::from(name), path: format!("/{action}") }
}

/// A genesis:// address, as written in a link or the address bar.
fn parse_internal(text: &str) -> Option<Url> {
    let rest = text.trim().strip_prefix("genesis://")?;
    let (name, action) = rest.split_once('/').unwrap_or((rest, ""));
    Some(internal(&name.to_ascii_lowercase(), action))
}

/// Where a link on the page leads, from `base`.
fn link_target(base: Option<Url>, href: &str) -> Option<Url> {
    parse_internal(href).or_else(|| base.and_then(|base| base.join(href))).or_else(|| Url::parse(href))
}

/// Where what's typed in the address bar leads (`None` for a new tab).
fn typed_target(typed: &str) -> Option<Url> {
    match typed {
        "start" => None,
        _ => Some(parse_internal(typed).unwrap_or_else(|| url::from_typed(typed))),
    }
}

/// A page's title, or its address's host if it has none.
fn title_or_host(entry: &Entry) -> String {
    match entry.title.trim() {
        "" => Url::parse(&entry.url).map_or_else(|| entry.url.clone(), |url| url.host().to_string()),
        title => title.to_string(),
    }
}

/// A list of pages as HTML, each as a link (and, with `remove`, a link to
/// take it off the list).
fn page_list(entries: &[Entry], remove: Option<&str>) -> String {
    let mut html = String::from("<ul>");
    for entry in entries {
        let host = Url::parse(&entry.url).map(|url| url.host().to_string()).unwrap_or_default();
        html.push_str(&format!("<li><a href=\"{}\">{}</a> <i>{}</i>", escape(&entry.url), escape(&title_or_host(entry)), escape(&host)));
        if let Some(remove) = remove {
            html.push_str(&format!(" (<a href=\"{remove}{}\">remove</a>)", url::encode_query(&entry.url)));
        }
        html.push_str("</li>");
    }
    html.push_str("</ul>");
    html
}

/// Whether two rectangles overlap.
fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// A five-pointed star centred on (cx, cy): filled, or just its outline.
fn draw_star(window: &mut Window, cx: i32, cy: i32, radius: f32, filled: bool, color: Color) {
    // Its points and the corners between them, going round from the top.
    const UNIT: [(f32, f32); 10] = [
        (0.0, -1.0),
        (0.2245, -0.3090),
        (0.9511, -0.3090),
        (0.3633, 0.1180),
        (0.5878, 0.8090),
        (0.0, 0.3820),
        (-0.5878, 0.8090),
        (-0.3633, 0.1180),
        (-0.9511, -0.3090),
        (-0.2245, -0.3090),
    ];
    let points: Vec<(f32, f32)> = UNIT.iter().map(|&(x, y)| (cx as f32 + x * radius, cy as f32 + y * radius)).collect();
    if filled {
        // Row by row: the spans between where the edges cross it.
        let (top, bottom) = ((cy as f32 - radius) as i32, (cy as f32 + radius) as i32 + 1);
        for row in top..=bottom {
            let y = row as f32 + 0.5;
            let mut crossings: Vec<f32> = Vec::new();
            for i in 0..points.len() {
                let (a, b) = (points[i], points[(i + 1) % points.len()]);
                if (a.1 <= y) != (b.1 <= y) {
                    crossings.push(a.0 + (y - a.1) / (b.1 - a.1) * (b.0 - a.0));
                }
            }
            crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
            for pair in crossings.chunks(2) {
                if let [from, to] = pair {
                    window.fill_rect(*from as i32, row, (*to - *from) as i32 + 1, 1, color);
                }
            }
        }
    }
    for i in 0..points.len() {
        let (a, b) = (points[i], points[(i + 1) % points.len()]);
        window.draw_line((a.0 as i32, a.1 as i32), (b.0 as i32, b.1 as i32), 1, color);
    }
}

/// A loading spinner: eight dots round (cx, cy), the brightest going round.
fn draw_spinner(window: &mut Window, cx: i32, cy: i32, color: Color, background: Color) {
    const DOTS: [(i32, i32); 8] = [(0, -5), (4, -4), (5, 0), (4, 4), (0, 5), (-4, 4), (-5, 0), (-4, -4)];
    let lead = (genesis::uptime_ms() / 90) as usize % DOTS.len();
    for (n, (dx, dy)) in DOTS.iter().enumerate() {
        let behind = (lead + DOTS.len() - n) % DOTS.len();
        let shade = color.mix(background, (behind * 30).min(220) as u8);
        window.fill_round_rect(cx + dx - 1, cy + dy - 1, 3, 3, 1, shade);
    }
}

impl Tab {
    fn new(uid: u64, target: Option<Url>, from: Option<Url>) -> Tab {
        Tab {
            uid,
            url: None,
            document: Document::default(),
            page: Page::default(),
            laid_out: 0,
            scroll: 0,
            aim: 0,
            back: Vec::new(),
            forward: Vec::new(),
            pending: Some(Request { url: target, form: None, from, history: History::First }),
            load: None,
            status: String::new(),
            hovered: None,
            pictures: Vec::new(),
            scaled: Vec::new(),
            picture_jobs: Vec::new(),
            pictures_changed: false,
            pictures_laid_out: 0,
            layout_ms: 0,
            boxes: Vec::new(),
            scripts: None,
            opened: 0,
            next_timer: None,
            jar: None,
            sheets: Vec::new(),
            env: Env { width: 1088.0, height: 640.0, dark: true },
            tree: None,
            styles: None,
            reader: false,
            timings: Timings::default(),
            text: false,
            players: player::Players::default(),
            media_jobs: Vec::new(),
            youtube_as_served: false,
        }
    }

    /// What the strip calls it.
    fn name(&self) -> String {
        let loading = self.pending.as_ref().map(|r| &r.url).or(self.load.as_ref().filter(|l| !l.committed).map(|l| &l.request.url));
        if let Some(target) = loading {
            return match target {
                Some(url) if url.scheme != INTERNAL => url.host().to_string(),
                _ => String::from("Loading…"),
            };
        }
        match (self.document.title.trim(), &self.url) {
            ("", Some(url)) => url.host().to_string(),
            ("", None) => String::from("New tab"),
            (title, _) => title.to_string(),
        }
    }

    fn loading(&self) -> bool {
        self.pending.is_some() || self.load.is_some()
    }

    /// Moves the page on toward where it's scrolling to, `ms` milliseconds
    /// on: quickly at first, then easing in (most of the way in about a
    /// sixth of a second), as on a Mac.
    fn glide(&mut self, ms: u64) {
        const EASE_MS: i64 = 55;
        let gap = (self.aim - self.scroll) as i64;
        if gap.abs() <= 1 {
            self.scroll = self.aim;
            return;
        }
        let step = gap * (ms as i64).min(EASE_MS) / EASE_MS;
        self.scroll += if step == 0 { gap.signum() as i32 } else { step as i32 };
    }

    fn max_scroll(&self, view: i32) -> i32 {
        (self.page.height - view).max(0)
    }

    /// Goes to `target` (the page shown goes on the Back list once the new
    /// one shows).
    fn go(&mut self, target: Option<Url>, form: Option<String>, from: Option<Url>) {
        self.pending = Some(Request { url: target, form, from, history: History::New });
    }

    fn go_back(&mut self) {
        if let Some(previous) = self.back.last() {
            self.pending = Some(Request { url: previous.clone(), form: None, from: None, history: History::Back });
        }
    }

    fn go_forward(&mut self) {
        if let Some(next) = self.forward.last() {
            self.pending = Some(Request { url: next.clone(), form: None, from: None, history: History::Forward });
        }
    }

    fn reload(&mut self) {
        let url = self.url.clone();
        self.pending = Some(Request { url, form: None, from: None, history: History::Reload });
    }

    /// Where the page's links are relative to.
    fn base(&self) -> Option<Url> {
        let url = self.url.clone()?;
        Some(self.document.base.as_deref().and_then(|base| url.join(base)).unwrap_or(url))
    }

    /// Sends form `form` (by `button`, if a button sent it).
    fn submit(&mut self, form: usize, button: Option<usize>) {
        let boxes = &self.boxes;
        let typed = |field: usize| boxes.get(field).and_then(Option::as_ref).map(|b| b.text().to_string());
        match form::submit(&self.document, form, &typed, button, self.base().as_ref()) {
            Some((target, answers)) => self.go(Some(target), answers, self.url.clone()),
            None => self.status = String::from("Browser can't tell where this form goes"),
        }
    }

    /// Shows a new page in the tab (its history changed as `history` says).
    fn show(&mut self, url: Option<Url>, document: Document, status: String, history: History) {
        match history {
            History::New => {
                self.back.push(self.url.clone());
                self.forward.clear();
            }
            History::Back => {
                self.back.pop();
                self.forward.push(self.url.clone());
            }
            History::Forward => {
                self.forward.pop();
                self.back.push(self.url.clone());
            }
            History::Reload | History::First => {}
        }
        self.players.silence();
        self.players = player::Players::default();
        self.media_jobs.clear();
        self.scripts = None;
        self.sheets = Vec::new();
        self.tree = None;
        self.styles = None;
        self.next_timer = None;
        self.url = url;
        self.document = document;
        self.laid_out = 0;
        (self.scroll, self.aim) = (0, 0);
        self.hovered = None;
        self.status = status;
        self.picture_jobs.clear();
        let count = self.document.images.len();
        self.pictures = (0..count).map(|i| if i < MAX_PICTURES { Slot::Waiting } else { Slot::Failed }).collect();
        self.scaled = (0..count).map(|_| None).collect();
        self.boxes = self
            .document
            .fields
            .iter()
            .map(|field| match field.control {
                Control::Text { secret } => Some(new_box(field, secret)),
                _ => None,
            })
            .collect();
    }

    /// Keeps the page's scripts (they've run), for its events and timers.
    fn attach_scripts(&mut self, mut scripts: Scripts, jar: Rc<RefCell<Jar>>) {
        self.jar = Some(jar);
        scripts.take_changed();
        let problems = scripts
            .page
            .borrow()
            .console
            .iter()
            .filter(|line| line.contains("Error") || line.starts_with("Uncaught") || line.starts_with("Couldn't load") || line.starts_with("Stopped"))
            .count();
        if problems > 0 {
            let plural = if problems == 1 { "problem" } else { "problems" };
            self.status = format!("{} · Scripts: {problems} {plural} (Ctrl+J shows them)", self.status);
        }
        self.opened = genesis::uptime_ms();
        self.scripts = Some(scripts);
        self.after_scripts();
    }

    /// Puts what's typed in the page's boxes where its scripts read it.
    fn sync_boxes(&mut self) {
        let Some(scripts) = &mut self.scripts else { return };
        for (field, typed) in self.document.fields.iter().zip(&self.boxes) {
            if let (Some(node), Some(typed)) = (field.node, typed) {
                scripts.set_value(node, typed.text());
            }
        }
    }

    /// Tells the page's scripts of an event on `node` (a click, say).
    /// Returns whether to go on and do what it does (follow the link): no
    /// script prevented it.
    fn fire(&mut self, node: Option<usize>, kind: &str) -> bool {
        let Some(node) = node else { return true };
        if self.scripts.is_none() {
            return true;
        }
        self.sync_boxes();
        let go = self.scripts.as_mut().is_none_or(|scripts| scripts.fire(node, kind));
        self.after_scripts();
        go
    }

    /// How long it is until the page's next timer is due, in milliseconds
    /// (at least 1; a minute, with none).
    fn until_timer(&self) -> u64 {
        let now = genesis::uptime_ms().saturating_sub(self.opened) as f64;
        self.next_timer.map_or(60_000, |due| (due - now).clamp(0.0, 60_000.0) as u64 + 1)
    }

    /// Runs the page's timers that are due. Returns whether the page shows
    /// differently.
    fn run_timers(&mut self) -> bool {
        let now = genesis::uptime_ms().saturating_sub(self.opened) as f64;
        if self.next_timer.is_none_or(|due| now < due) {
            return false;
        }
        self.sync_boxes();
        if let Some(scripts) = &mut self.scripts {
            scripts.tick(now);
        }
        self.after_scripts()
    }

    /// Hands the page's scripts what the network has brought them. Returns
    /// whether the page shows differently.
    fn pump_scripts(&mut self) -> bool {
        let Some(scripts) = &mut self.scripts else { return false };
        if !scripts.network_busy() {
            return false;
        }
        if scripts.pump_network() { self.after_scripts() } else { false }
    }

    /// What the scripts did: the page shown again if they changed it, where
    /// they sent it, what they said. Returns whether that shows.
    fn after_scripts(&mut self) -> bool {
        let Some(scripts) = &mut self.scripts else { return false };
        self.next_timer = scripts.next_timer();
        // Cookies a script set to last are saved.
        if scripts.take_cookies_changed()
            && let Some(jar) = &self.jar
        {
            saved::save_jar(&jar.borrow());
        }
        let alerts = scripts.take_alerts();
        let navigation = scripts.take_navigation();
        let rendered = scripts.take_changed().then(|| render(&scripts.page.borrow().tree, &self.sheets, &self.env, self.reader));
        let document = rendered.map(|(document, styles)| {
            self.styles = styles;
            document
        });
        let mut shows = false;
        if let Some(last) = alerts.last() {
            self.status = format!("The page says: {last}");
            shows = true;
        }
        if let Some(document) = document {
            self.replace_document(document);
            shows = true;
        }
        if let Some(target) = navigation.and_then(|target| Url::parse(&target)) {
            self.go(Some(target), None, self.url.clone());
            shows = true;
        }
        shows
    }

    /// Switches between the page's own layout and a reader view.
    fn toggle_reader(&mut self) {
        // A YouTube page read from its data: load it as served instead
        // (or back again).
        if self.url.as_ref().is_some_and(|u| youtube::is_youtube(u.host())) && (self.youtube_as_served || self.scripts.is_none() && self.tree.is_none()) {
            self.youtube_as_served = !self.youtube_as_served;
            self.reader = false;
            self.status = String::from(if self.youtube_as_served { "YouTube as served: its own page and scripts (Alt+R for Browser's reading of it)" } else { "YouTube read from its data (Alt+R for the page as served)" });
            self.reload();
            return;
        }
        self.reader = !self.reader;
        let rendered = match (&self.scripts, &self.tree) {
            (Some(scripts), _) => Some(render(&scripts.page.borrow().tree, &self.sheets, &self.env, self.reader)),
            (None, Some(tree)) => Some(render(tree, &self.sheets, &self.env, self.reader)),
            (None, None) => None,
        };
        match rendered {
            Some((document, styles)) => {
                self.styles = styles;
                self.replace_document(document);
                (self.scroll, self.aim) = (0, 0);
                self.status = String::from(if self.reader { "Reader view: just the page's text (Alt+R for its own layout)" } else { "The page's own layout (Alt+R for a reader view)" });
            }
            None => self.status = String::from("This page has nothing else to show"),
        }
    }

    /// Shows the page again, changed (by its scripts, or as more of it
    /// came). Pictures already fetched stay, and so do boxes whose words
    /// the scripts didn't change.
    fn replace_document(&mut self, document: Document) {
        let old_sources: Vec<String> = self.document.images.iter().map(|p| p.source.clone()).collect();
        let mut old_pictures: Vec<Option<Slot>> = core::mem::take(&mut self.pictures).into_iter().map(Some).collect();
        let mut old_scaled = core::mem::take(&mut self.scaled);
        let mut old_boxes: Vec<(Option<usize>, Option<TextField>)> = self.document.fields.iter().map(|f| f.node).zip(core::mem::take(&mut self.boxes)).collect();
        for (i, picture) in document.images.iter().enumerate() {
            let kept = (0..old_sources.len()).find(|&j| old_sources[j] == picture.source && old_pictures[j].is_some());
            match kept {
                Some(j) => {
                    self.pictures.push(old_pictures[j].take().unwrap_or(Slot::Failed));
                    self.scaled.push(old_scaled.get_mut(j).and_then(Option::take));
                }
                None => {
                    self.pictures.push(if i < MAX_PICTURES { Slot::Waiting } else { Slot::Failed });
                    self.scaled.push(None);
                }
            }
        }
        self.boxes = document
            .fields
            .iter()
            .map(|field| match field.control {
                Control::Text { secret } => {
                    let same = |(node, text): &&mut (Option<usize>, Option<TextField>)| *node == field.node && text.as_ref().is_some_and(|t| t.text() == field.value);
                    let kept = field.node.and_then(|_| old_boxes.iter_mut().find(same)).and_then(|(_, text)| text.take());
                    Some(kept.unwrap_or_else(|| new_box(field, secret)))
                }
                _ => None,
            })
            .collect();
        self.document = document;
        self.laid_out = 0;
        self.hovered = None;
    }

    /// The address picture `index` comes from (`None` for one held in a
    /// data: address, or one that isn't an address).
    fn picture_address(&self, index: usize) -> Option<String> {
        let source = &self.document.images.get(index)?.source;
        if source.trim_start().starts_with("data:") {
            return None;
        }
        self.base().and_then(|base| base.join(source)).or_else(|| Url::parse(source)).map(|u| u.to_string())
    }

    /// How many pictures are still coming, and how many are to come at
    /// all (those beyond the most fetched don't count).
    fn picture_counts(&self) -> (usize, usize) {
        let waiting = self.pictures.iter().filter(|s| matches!(s, Slot::Waiting)).count();
        (waiting, self.pictures.len().min(MAX_PICTURES))
    }

    /// The first box to type in, if the page has one.
    fn first_box(&self) -> Option<usize> {
        self.boxes.iter().position(Option::is_some)
    }

    /// The button that sends form `form` when Enter is pressed in one of
    /// its boxes: its first.
    fn default_button(&self, form: usize) -> Option<usize> {
        self.document.fields.iter().position(|f| f.form == form && f.control == Control::Submit)
    }
}

impl Browser {
    fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.current]
    }

    fn tab_index(&self, uid: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.uid == uid)
    }

    fn page_rect(&self) -> Rect {
        Rect::new(0, TOP, self.ui.width(), self.ui.height() - TOP - STATUS_BAR)
    }

    /// Genesis's fonts, read from the boot drive the first time a page
    /// needs them (`None` if they can't be: pages are then laid out and
    /// drawn in the desktop's own faces, Latin only).
    fn text(&mut self) -> Option<Rc<TextMeasure>> {
        if !self.text_read {
            self.text_read = true;
            let started = genesis::cycles();
            let mut fonts = genesis_text::Fonts::new();
            let found = fonts.load_standard(|name| genesis::read_file(&format!("{FONTS}/{name}")).ok());
            self.text = TextMeasure::new(fonts).map(Rc::new);
            genesis::println!("browser-timing: {found} fonts read from {FONTS} in {} ms", (genesis::cycles() - started) / 2_688_000);
        }
        self.text.clone()
    }

    /// Scrolls by `pixels`, gliding there.
    fn scroll_by(&mut self, pixels: i32) {
        let view = self.page_rect().h;
        let tab = self.tab();
        tab.aim = (tab.aim + pixels).clamp(0, tab.max_scroll(view));
    }

    /// What the pointer is over that drawing shows: the link under it, and
    /// whether it's on the page at all (off it, the toolbar's buttons light
    /// up under it).
    fn pointer_state(&self) -> (Option<usize>, bool) {
        let page = self.page_rect();
        let (x, y) = self.mouse;
        let on_page = page.contains((x, y)) && x < page.right() - SCROLLBAR && !self.overlays.iter().any(|o| o.contains((x, y)));
        (self.tabs[self.current].hovered, on_page)
    }

    /// Whether anything is going on that the main loop should keep
    /// looking after (rather than wait for the next event).
    fn busy(&self) -> bool {
        self.tabs[self.current].next_timer.is_some() || self.working()
    }

    /// Whether something is on its way or playing, that needs looking at
    /// again and again.
    fn working(&self) -> bool {
        let tab = &self.tabs[self.current];
        self.tabs.iter().any(|t| t.loading() || !t.picture_jobs.is_empty() || t.pictures_changed || t.scripts.as_ref().is_some_and(Scripts::network_busy))
            || tab.scripts.as_ref().is_some_and(Scripts::media_active)
            || self.downloads.going() > 0
            || !self.net.inbox.is_empty()
    }

    /// The shown tab's media: fetches started and stopped, decoders and
    /// sound fed, the clock moved. Returns whether to draw again.
    fn media(&mut self) -> bool {
        let current = self.current;
        let uid = self.tabs[current].uid;
        let Some(scripts) = &mut self.tabs[current].scripts else { return false };
        let fetches = scripts.take_media_fetches();
        for fetch in fetches {
            match fetch {
                genesis_web::media::Fetch::Start { element, url, generation } => {
                    let job = self.net.submit(Job::get(&url, loader::Kind::Stream, 1), uid, Route::Media { element, generation });
                    self.tabs[current].media_jobs.push((element, job));
                }
                genesis_web::media::Fetch::Cancel(element) => {
                    let tab = &mut self.tabs[current];
                    for (_, job) in tab.media_jobs.iter().filter(|(e, _)| *e == element) {
                        self.net.cancel(*job);
                    }
                    tab.media_jobs.retain(|(e, _)| *e != element);
                }
            }
        }
        let tab = &mut self.tabs[current];
        let Some(scripts) = &mut tab.scripts else { return false };
        let pictures = tab.players.update(scripts);
        let playing = tab.players.playing(scripts);
        let shows = tab.after_scripts();
        // While playing, the controls' clock moves too.
        pictures || shows || playing && genesis::uptime_ms().saturating_sub(self.drawn_at) >= 250
    }

    /// The page's media elements that show something: their node, model
    /// handle, whether a video, whether with controls, the layer they're
    /// drawn in, and their content box in the window.
    fn media_boxes(&self) -> Vec<(dom::NodeId, genesis_media::ElementId, bool, bool, u32, Rect)> {
        let page = self.page_rect();
        let tab = &self.tabs[self.current];
        let Some(scripts) = &tab.scripts else { return Vec::new() };
        let page_ref = scripts.page.borrow();
        let host = &page_ref.media;
        let mut out = Vec::new();
        for (node, e) in host.all() {
            let Some(frame) = tab.page.frame(node) else { continue };
            let video = host.media.is_video(e);
            let controls = host.media.controls(e);
            if !video && !controls {
                continue;
            }
            let x = frame.x + frame.border[3] + frame.padding[3];
            let y = frame.y + frame.border[0] + frame.padding[0];
            let w = frame.width - frame.border[1] - frame.border[3] - frame.padding[1] - frame.padding[3];
            let h = frame.height - frame.border[0] - frame.border[2] - frame.padding[0] - frame.padding[2];
            if w < 1.0 || h < 1.0 {
                continue;
            }
            let px = |v: f32| if v >= 0.0 { (v + 0.5) as i32 } else { (v - 0.5) as i32 };
            let rect = Rect::new(px(x), page.y - tab.scroll + px(y), px(w), px(h));
            out.push((node, e, video, controls, frame.layer, rect));
        }
        out
    }

    /// The element shown full screen (the page asked, or its controls'
    /// button): the video at or in it.
    fn fullscreen_video(&self) -> Option<(dom::NodeId, genesis_media::ElementId)> {
        let scripts = self.tabs[self.current].scripts.as_ref()?;
        let node = scripts.fullscreen()?;
        let page = scripts.page.borrow();
        let host = &page.media;
        host.all().into_iter().find(|&(n, e)| host.media.is_video(e) && (n == node || page.tree.contains(node, n)))
    }

    /// A click on a media element's controls (or full screen). Returns
    /// whether it was one (and the page shouldn't have it).
    fn media_click(&mut self, x: i32, y: i32) -> bool {
        let full = self.fullscreen_video();
        let hit = match full {
            Some((_, e)) => {
                let (w, h) = (self.ui.width(), self.ui.height());
                player::control_at(x, y, 0, 0, w, h, true).map(|c| (e, c, Rect::new(0, 0, w, h), true, true))
            }
            None => self
                .media_boxes()
                .into_iter()
                .filter(|b| b.3)
                .find_map(|(_, e, video, _, _, r)| player::control_at(x, y, r.x, r.y, r.w, r.h, video).map(|c| (e, c, r, video, false))),
        };
        let Some((e, control, r, video, is_full)) = hit else { return false };
        let tab = &mut self.tabs[self.current];
        let Some(scripts) = &mut tab.scripts else { return false };
        scripts.media_user_activation();
        {
            let mut host = scripts.media();
            let m = &mut host.media;
            match control {
                player::Control::PlayPause | player::Control::Picture => {
                    if m.paused(e) {
                        let _ = m.play(e);
                    } else {
                        m.pause(e);
                    }
                }
                player::Control::Bar => {
                    let t = player::bar_time(x, r.x, r.w, video, m.duration(e));
                    m.set_current_time(e, t);
                }
                player::Control::Mute => {
                    let muted = m.muted(e);
                    m.set_muted(e, !muted);
                }
                player::Control::Fullscreen => {}
            }
        }
        if control == player::Control::Fullscreen {
            if is_full {
                scripts.exit_fullscreen();
            } else {
                let node = scripts.media().node(e);
                if let Some(node) = node {
                    scripts.request_fullscreen(node);
                }
            }
        }
        scripts.media_pump();
        tab.after_scripts();
        // A click on the picture itself still goes to the page.
        control != player::Control::Picture || is_full
    }

    fn new_uid(&mut self) -> u64 {
        self.next_uid += 1;
        self.next_uid
    }

    /// Opens a tab, shown at once, for `target` (a new tab's page if none).
    fn open_tab(&mut self, target: Option<Url>) {
        if self.tabs.len() >= MAX_TABS {
            self.tab().status = format!("That's the most tabs Browser keeps open ({MAX_TABS}): close one first");
            return;
        }
        let uid = self.new_uid();
        self.tabs.insert((self.current + 1).min(self.tabs.len()), Tab::new(uid, target, None));
        self.current = if self.tabs.len() == 1 { 0 } else { self.current + 1 };
        self.address.set_text("");
    }

    /// Closes tab `index`; the last one closing leaves a new tab.
    fn close_tab(&mut self, index: usize) {
        let uid = self.tabs[index].uid;
        self.net.cancel_tab(uid);
        if self.tabs.len() == 1 {
            let uid = self.new_uid();
            self.tabs[0] = Tab::new(uid, None, None);
        } else {
            self.tabs.remove(index);
            if self.current > index || self.current == self.tabs.len() {
                self.current = self.current.saturating_sub(1);
            }
        }
        self.switch_to(self.current);
    }

    fn switch_to(&mut self, index: usize) {
        self.current = index.min(self.tabs.len() - 1);
        let tab = &self.tabs[self.current];
        let shown = tab.load.as_ref().map(|l| l.url.clone()).or_else(|| tab.url.clone());
        let text = shown.as_ref().map(ToString::to_string).unwrap_or_default();
        self.address.set_text(&text);
        self.ui.focus(PAGE);
    }

    /// Starts the navigations tabs asked for. Returns whether any did.
    fn start_pending(&mut self) -> bool {
        let mut any = false;
        for index in 0..self.tabs.len() {
            if let Some(request) = self.tabs[index].pending.take() {
                self.start(index, request);
                any = true;
            }
        }
        any
    }

    /// Starts loading `request` in tab `index`: Browser's own pages at
    /// once; pages from the web by handing the request to the loader.
    fn start(&mut self, index: usize, request: Request) {
        let uid = self.tabs[index].uid;
        // Whatever it was loading stops.
        self.stop(index, false);
        let new_tab = request.url.is_none();
        match request.url.clone() {
            None => {
                let document = html::parse(&self.new_tab_page());
                self.net.cancel_tab(uid);
                self.tabs[index].show(None, document, String::new(), request.history);
            }
            Some(url) if url.scheme == INTERNAL => {
                let (url, html) = self.internal_page(&url);
                self.net.cancel_tab(uid);
                self.tabs[index].show(Some(url), html::parse(&html), String::new(), request.history);
            }
            Some(url) => {
                let url = url::unwrap_redirect(url);
                // Asked for by another site's page? (Browser's own pages
                // count as the user's.)
                let cross_site = request.from.as_ref().is_some_and(|from| from.scheme != INTERNAL && cookies::site(from.host()) != cookies::site(url.host()));
                let mut load = Load {
                    request,
                    url,
                    job: None,
                    redirects: 0,
                    cross_site,
                    status: 0,
                    headers: Vec::new(),
                    body: Vec::new(),
                    total: None,
                    complete: false,
                    head_at: None,
                    shown_len: 0,
                    shown_at: 0,
                    partials: 0,
                    preview: None,
                    whole: None,
                    sheets: Vec::new(),
                    sheet_bytes: 0,
                    scripts: Vec::new(),
                    committed: false,
                    cached: false,
                    started: genesis::cycles(),
                    marks: Vec::new(),
                };
                let form = load.request.form.clone();
                self.request_page(uid, &mut load, form);
                let tab = &mut self.tabs[index];
                tab.load = Some(load);
                tab.timings = Timings { started: Some((genesis::cycles(), genesis::uptime_ms())), ..Timings::default() };
            }
        }
        if index == self.current {
            self.typing = false;
            let tab = &self.tabs[index];
            let shown = tab.load.as_ref().map(|l| l.url.clone()).or_else(|| tab.url.clone());
            self.address.set_text(&shown.as_ref().map(ToString::to_string).unwrap_or_default());
            let first = tab.first_box().filter(|_| new_tab);
            self.ui.focus(first.map_or(PAGE, |field| FIELD + field as u32));
        }
    }

    /// Asks for the page `load` is at now (sending `form`, a form's
    /// answers, if there are some), with the site's cookies.
    fn request_page(&mut self, uid: u64, load: &mut Load, form: Option<String>) {
        let context = Context { cross_site: load.cross_site, post: form.is_some() };
        let cookie = self.saved.cookie_header(&load.url, context);
        let mut headers = vec![(String::from("Accept"), String::from("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"))];
        if form.is_some() {
            headers.push((String::from("Content-Type"), String::from("application/x-www-form-urlencoded")));
        }
        let job = Job {
            url: load.url.to_string(),
            method: String::from(if form.is_some() { "POST" } else { "GET" }),
            headers,
            body: form,
            cookie,
            kind: loader::Kind::Page,
            follow: false,
            cache: if load.request.history == History::Reload && load.redirects == 0 { Mode::Revalidate } else { Mode::Normal },
            priority: PAGE_FIRST,
        };
        load.job = Some(self.net.submit(job, uid, Route::Page));
    }

    /// Stops tab `index` loading (Esc, Stop): the page shown stays (with
    /// what's come of it, if it's the new one). With `say`, its pictures
    /// stop too and the status bar says so.
    fn stop(&mut self, index: usize, say: bool) {
        let uid = self.tabs[index].uid;
        let Some(load) = self.tabs[index].load.take() else { return };
        self.net.cancel_load(uid);
        let tab = &mut self.tabs[index];
        if say {
            tab.status = String::from(if load.committed { "Stopped: the page is as far as it had come" } else { "Stopped" });
            self.net.cancel_pictures(uid);
            let tab = &mut self.tabs[index];
            tab.picture_jobs.clear();
            for slot in &mut tab.pictures {
                if matches!(slot, Slot::Waiting) {
                    *slot = Slot::Failed;
                }
            }
            tab.laid_out = 0;
        }
        if index == self.current {
            let text = self.tabs[index].url.as_ref().map(ToString::to_string).unwrap_or_default();
            self.address.set_text(&text);
        }
    }

    /// Takes in what the network has brought, and moves each tab's loading
    /// on. Returns whether anything shows differently.
    fn pump(&mut self) -> bool {
        let mut changed = false;
        for (id, event) in self.net.inbox.take() {
            let Some((uid, route)) = self.net.routes.remove(&id) else { continue };
            changed |= self.arrived(id, uid, route, event);
        }
        for index in 0..self.tabs.len() {
            let shown = index == self.current;
            changed |= self.advance(index) && shown;
            changed |= self.tabs[index].pump_scripts() && shown;
            changed |= self.settle_pictures(index) && shown;
        }
        // The downloads list follows its downloads.
        let showing_downloads = self.tabs[self.current].url.as_ref().is_some_and(|u| u.scheme == INTERNAL && u.authority == "downloads");
        if self.downloads.changed && showing_downloads && genesis::uptime_ms().saturating_sub(self.drawn_at) >= 400 {
            self.downloads.changed = false;
            let html = self.downloads.page();
            self.tab().replace_document(html::parse(&html));
            changed = true;
        }
        // The cache's list is saved now and then.
        if genesis::uptime_ms().saturating_sub(self.cache_saved_at) > 30_000 {
            self.cache_saved_at = genesis::uptime_ms();
            self.net.loader.save_cache_index();
        }
        changed
    }

    /// What came for job `id`, which is for tab `uid`'s `route`. Returns
    /// whether it shows (if that tab is shown).
    fn arrived(&mut self, id: JobId, uid: u64, route: Route, event: loader::Event) -> bool {
        use loader::Event as E;
        if let Route::Download = route {
            return self.download_event(id, event);
        }
        let Some(index) = self.tab_index(uid) else {
            self.net.loader.cancel(id);
            return false;
        };
        let shown = index == self.current;
        let env = self.tabs[index].env;
        match route {
            Route::Media { element, generation } => {
                let tab = &mut self.tabs[index];
                let Some(scripts) = &mut tab.scripts else {
                    self.net.loader.cancel(id);
                    return false;
                };
                let more = {
                    let mut host = scripts.media();
                    let m = &mut host.media;
                    match event {
                        E::Head { status, .. } if status >= 400 => {
                            m.feed_failed(element, generation, &format!("the server answered {status}"));
                            false
                        }
                        E::Head { .. } => true,
                        E::Data(bytes) => m.feed(element, generation, &bytes),
                        E::Done(body) => {
                            if let Some(body) = body {
                                m.feed(element, generation, &body);
                            }
                            m.feed_end(element, generation);
                            false
                        }
                        E::Failed(problem) => {
                            m.feed_failed(element, generation, &problem);
                            false
                        }
                        _ => true,
                    }
                };
                if more {
                    self.net.routes.insert(id, (uid, Route::Media { element, generation }));
                } else {
                    tab.media_jobs.retain(|(_, job)| *job != id);
                }
                scripts.media_pump();
                return tab.after_scripts() && shown;
            }
            Route::Page => {
                if self.tabs[index].load.as_ref().is_none_or(|load| load.job != Some(id)) {
                    return false;
                }
                match event {
                    E::Head { status, headers, url, cached } => {
                        let load = self.tabs[index].load.as_mut().expect("loading");
                        load.cached = cached;
                        let response = Response { status, headers, body: Vec::new() };
                        let at = Url::parse(&url).unwrap_or_else(|| load.url.clone());
                        self.saved.take_cookies(&at, &response);
                        if let Some(next) = response.redirect().and_then(|location| at.join(location)) {
                            // Followed here (with the cookies it set).
                            self.net.cancel(id);
                            let mut load = self.tabs[index].load.take().expect("loading");
                            load.redirects += 1;
                            load.url = url::unwrap_redirect(next);
                            if load.redirects > 8 {
                                self.tabs[index].load = Some(load);
                                self.fail_load(index, message("Too many redirects", &[String::from("The site kept sending Browser elsewhere.")]));
                                return shown;
                            }
                            self.request_page(uid, &mut load, None);
                            if shown {
                                self.address.set_text(&load.url.to_string());
                            }
                            self.tabs[index].load = Some(load);
                            return shown;
                        }
                        load.status = status;
                        load.total = response.header("content-length").and_then(|v| v.trim().parse().ok());
                        load.headers = response.headers;
                        load.head_at = Some(genesis::uptime_ms());
                        load.mark("head");
                        self.net.routes.insert(id, (uid, Route::Page));
                        shown
                    }
                    E::Data(bytes) => {
                        let load = self.tabs[index].load.as_mut().expect("loading");
                        if load.body.len() < MAX_PAGE {
                            load.body.extend_from_slice(&bytes);
                        }
                        self.net.routes.insert(id, (uid, Route::Page));
                        // (The bar and the status bar follow every 100 ms,
                        // with the spinner.)
                        false
                    }
                    E::Done(_) => {
                        let load = self.tabs[index].load.as_mut().expect("loading");
                        load.complete = true;
                        load.job = None;
                        let size = load.body.len() / 1024;
                        load.mark(&format!("all-in({size}KB)"));
                        shown
                    }
                    E::Downloading { path, name, total } => {
                        let load = self.tabs[index].load.take().expect("loading");
                        self.net.cancel_load(uid);
                        let tab = &mut self.tabs[index];
                        tab.status = format!("Downloading {name} to {}", downloads::FOLDER);
                        self.downloads.list.push(downloads::Download {
                            job: id,
                            url: load.url.to_string(),
                            name,
                            path,
                            received: 0,
                            total,
                            state: downloads::State::Going,
                            started: genesis::uptime_ms(),
                            finished: None,
                        });
                        self.downloads.changed = true;
                        self.net.routes.insert(id, (uid, Route::Download));
                        if shown {
                            let text = self.tabs[index].url.as_ref().map(ToString::to_string).unwrap_or_default();
                            self.address.set_text(&text);
                        }
                        shown
                    }
                    E::Failed(why) => {
                        let address = self.tabs[index].load.as_ref().map(|l| l.url.to_string()).unwrap_or_default();
                        let document = if why.starts_with("Browser can't download") {
                            message("Can't download this", &[format!("{why}."), format!("({address})")])
                        } else {
                            message("Couldn't open this page", &[format!("Browser couldn't get {address}: {why}."), String::from("Check the network with 'net' in the terminal, or try again.")])
                        };
                        self.fail_load(index, document);
                        shown
                    }
                    _ => false,
                }
            }
            Route::Sheet(url) => {
                let Some(load) = &mut self.tabs[index].load else { return false };
                let Some(at) = load.sheets.iter().position(|s| s.url == url) else { return false };
                match event {
                    E::Head { status, .. } if status != 200 => {
                        self.net.cancel(id);
                        load.sheets[at].failed = true;
                    }
                    E::Head { .. } => {
                        self.net.routes.insert(id, (uid, Route::Sheet(url)));
                    }
                    E::Done(Some(body)) if load.sheet_bytes + body.len() > MAX_SHEETS_TOTAL => load.sheets[at].failed = true,
                    E::Done(Some(body)) => {
                        load.sheet_bytes += body.len();
                        let sheet = css::parse(&decode_text(&body, "text/css"));
                        let base = Url::parse(&url);
                        let mut count = load.sheets.len() + load.sheets.iter().map(|s| s.imports.len()).sum::<usize>();
                        let mut imports = Vec::new();
                        for (import, media) in &sheet.imports {
                            if count < MAX_SHEETS
                                && css::media_matches(media, &env)
                                && let Some(target) = base.as_ref().and_then(|b| b.join(import))
                            {
                                count += 1;
                                let address = target.to_string();
                                self.net.submit(Job::get(&address, loader::Kind::Whole { limit: MAX_SHEET_SIZE }, SHEETS_NEXT), uid, Route::Import(url.clone(), address.clone()));
                                imports.push(ImportLoad { url: address, sheet: None, done: false });
                            }
                        }
                        let load = self.tabs[index].load.as_mut().expect("loading");
                        load.sheets[at].sheet = Some(sheet);
                        load.sheets[at].imports = imports;
                    }
                    E::Done(None) | E::Failed(_) => load.sheets[at].failed = true,
                    _ => {}
                }
                false
            }
            Route::Import(sheet, url) => {
                let Some(load) = &mut self.tabs[index].load else { return false };
                let Some(import) = load.sheets.iter_mut().find(|s| s.url == sheet).and_then(|s| s.imports.iter_mut().find(|i| i.url == url)) else { return false };
                match event {
                    E::Head { status, .. } if status != 200 => {
                        self.net.cancel(id);
                        import.done = true;
                    }
                    E::Head { .. } => {
                        self.net.routes.insert(id, (uid, Route::Import(sheet, url)));
                    }
                    E::Done(body) => {
                        let body = body.filter(|b| load.sheet_bytes + b.len() <= MAX_SHEETS_TOTAL);
                        load.sheet_bytes += body.as_ref().map_or(0, Vec::len);
                        import.sheet = body.map(|b| css::parse(&decode_text(&b, "text/css")));
                        import.done = true;
                    }
                    E::Failed(_) => import.done = true,
                    _ => {}
                }
                false
            }
            Route::Script(url) => {
                let Some(load) = &mut self.tabs[index].load else { return false };
                let Some(script) = load.scripts.iter_mut().find(|s| s.url == url) else { return false };
                match event {
                    E::Head { status, .. } if status != 200 => {
                        self.net.cancel(id);
                        script.text = Some(None);
                    }
                    E::Head { .. } => {
                        self.net.routes.insert(id, (uid, Route::Script(url)));
                    }
                    E::Done(body) => script.text = Some(body.map(|b| decode_text(&b, ""))),
                    E::Failed(_) => script.text = Some(None),
                    _ => {}
                }
                false
            }
            Route::Picture(address) => {
                let tab = &mut self.tabs[index];
                tab.picture_jobs.retain(|(job, _)| *job != id);
                let image = match event {
                    E::Picture(image) => Some(image),
                    _ => None,
                };
                for i in 0..tab.document.images.len() {
                    if matches!(tab.pictures.get(i), Some(Slot::Waiting)) && tab.picture_address(i).as_deref() == Some(address.as_str()) {
                        // Scripts measuring the page see the picture's size
                        // (as delivered: big ones come shrunk).
                        if let (Some(image), Some(scripts)) = (&image, tab.scripts.as_mut()) {
                            scripts.picture_size(&tab.document.images[i].source, image.width, image.height);
                        }
                        tab.pictures[i] = match &image {
                            Some(image) => Slot::Loaded(image.clone()),
                            None => Slot::Failed,
                        };
                    }
                }
                tab.pictures_changed = true;
                false
            }
            Route::Download => false,
        }
    }

    /// What came for a download. Returns whether it shows.
    fn download_event(&mut self, id: JobId, event: loader::Event) -> bool {
        use loader::Event as E;
        let Some(download) = self.downloads.find(id) else { return false };
        let mut finished = false;
        match event {
            E::Progress(saved) => download.received = saved,
            E::Done(_) => {
                download.state = downloads::State::Done;
                download.finished = Some(genesis::uptime_ms());
                finished = true;
            }
            E::Failed(why) => {
                download.state = downloads::State::Failed(why);
                download.finished = Some(genesis::uptime_ms());
                finished = true;
            }
            _ => {}
        }
        if finished {
            let line = format!("{}: {}", download.name, download.describe());
            genesis::println!("browser-download: {line}");
            self.tab().status = line;
        } else {
            self.net.routes.insert(id, (0, Route::Download));
        }
        self.downloads.changed = true;
        true
    }

    /// Ends tab `index`'s loading with `document` (an error, say), shown.
    fn fail_load(&mut self, index: usize, document: Document) {
        let uid = self.tabs[index].uid;
        let Some(load) = self.tabs[index].load.take() else { return };
        self.net.cancel_tab(uid);
        let history = if load.committed { History::Reload } else { load.request.history };
        self.tabs[index].show(Some(load.url), document, String::new(), history);
        if index == self.current {
            let text = self.tabs[index].url.as_ref().map(ToString::to_string).unwrap_or_default();
            self.address.set_text(&text);
        }
    }

    /// Moves tab `index`'s loading on: shows what's come of the page once
    /// there's enough (and its style sheets so far), and once it's all in
    /// (with its style sheets and scripts), runs its scripts and shows it
    /// whole. Returns whether it shows differently.
    fn advance(&mut self, index: usize) -> bool {
        let uid = self.tabs[index].uid;
        let env = self.tabs[index].env;
        let reader = self.tabs[index].reader;
        let Some(load) = &mut self.tabs[index].load else { return false };
        if load.head_at.is_none() {
            return false;
        }
        let now = genesis::uptime_ms();
        let youtube = youtube::is_youtube(load.url.host()) && !self.tabs[index].youtube_as_served;
        let Some(load) = &mut self.tabs[index].load else { return false };
        if !load.complete {
            if !load.is_html() || youtube || load.status >= 400 {
                return false;
            }
            // More of the page to show?
            let enough = load.partials < MAX_PARTIALS
                && load.shown_len < PARTIAL_MOST
                && load.body.len() >= PARTIAL_FIRST
                && load.body.len() >= load.shown_len * 2
                && now.saturating_sub(load.shown_at) >= PARTIAL_EVERY_MS;
            if enough {
                load.partials += 1;
                let part = &load.body[..load.body.len().min(PARTIAL_MOST)];
                let text = decode_text(whole_tags(part), load.header("content-type").unwrap_or(""));
                let tree = dom::parse(&text);
                discover(&mut self.net, uid, load, &tree, &env);
                load.shown_len = load.body.len().min(PARTIAL_MOST);
                load.shown_at = now;
                load.preview = Some(tree);
            }
            // (First showing waits for the style sheets found so far, so
            // the page doesn't show unstyled and then jump.)
            let sheets_waited = load.sheets_done() || load.head_at.is_some_and(|at| now.saturating_sub(at) > SHEETS_WAIT_MS);
            if load.preview.is_some() && sheets_waited {
                let tree = load.preview.take().expect("a preview");
                let before = genesis::cycles();
                let (document, styles) = with_sheets(load, &tree, &env, |sheets| render(&tree, sheets, &env, reader));
                let took = (genesis::cycles() - before) / 2_688_000;
                let size = load.shown_len / 1024;
                load.mark(&format!("shown-so-far({size}KB,styled-in-{took}ms)"));
                self.show_progress(index, tree, document, styles);
                return true;
            }
            return false;
        }
        // All of it is in.
        if load.whole.is_none() {
            if !load.is_html() {
                let document = self.plain_document(index);
                self.finish(index, document, None, None, None);
                return true;
            }
            let text = decode_text(&load.body, load.header("content-type").unwrap_or(""));
            if let Some(document) = youtube.then(|| youtube::read(&load.url, &text)).flatten() {
                self.finish(index, document, None, None, None);
                return true;
            }
            let tree = dom::parse(&text);
            load.mark("read-whole");
            discover(&mut self.net, uid, load, &tree, &env);
            load.whole = Some((tree, now));
        }
        let Some((_, since)) = &load.whole else { return false };
        let waited = now.saturating_sub(*since);
        let sheets_ready = load.sheets_done() || waited > SHEETS_WAIT_MS;
        let scripts_ready = load.scripts_done() || waited > SCRIPTS_WAIT_MS;
        if !(sheets_ready && scripts_ready) {
            return false;
        }
        load.mark(&format!("sheets({})-scripts({})-in", load.sheets.len(), load.scripts.len()));
        self.finish_html(index);
        true
    }

    /// A page that isn't HTML, all in, as a document to show.
    fn plain_document(&mut self, index: usize) -> Document {
        let load = self.tabs[index].load.as_ref().expect("loading");
        let kind = load.content_type();
        let address = load.url.to_string();
        if kind.starts_with("text/") || kind.contains("json") || kind.contains("javascript") {
            let run = Run { text: decode_text(&load.body, load.header("content-type").unwrap_or("")), code: true, ..Run::default() };
            Document { blocks: vec![Block { kind: Kind::Preformatted, runs: vec![run], ..Block::default() }], ..Document::default() }
        } else if kind.starts_with("image/") && load.status < 400 {
            // A picture on its own: shown as a page of just it.
            let name = downloads::file_name(&load.url, None);
            html::parse(&format!("<title>{}</title><p><img src=\"{}\"></p>", escape(&name), escape(&address)))
        } else {
            message("Browser can't show this", &[format!("{address} is a file of type {kind}, and the server said {}.", load.status)])
        }
    }

    /// Shows what's come of a page so far (the first time, in place of the
    /// page before).
    fn show_progress(&mut self, index: usize, tree: dom::Tree, document: Document, styles: Option<Styles>) {
        let uid = self.tabs[index].uid;
        let load = self.tabs[index].load.as_mut().expect("loading");
        let committed = core::mem::replace(&mut load.committed, true);
        let (url, history) = (load.url.clone(), load.request.history);
        if committed {
            self.tabs[index].replace_document(document);
        } else {
            // The page before goes, with the pictures it was waiting for.
            self.net.cancel_pictures(uid);
            self.tabs[index].show(Some(url), document, String::new(), history);
        }
        let tab = &mut self.tabs[index];
        tab.tree = Some(tree);
        tab.styles = styles;
        self.request_pictures(index);
    }

    /// The page is all in, with its style sheets and scripts: runs its
    /// scripts and shows it.
    fn finish_html(&mut self, index: usize) {
        let env = self.tabs[index].env;
        let reader = self.tabs[index].reader;
        let jar = self.saved.jar.clone();
        let measure = if reader { None } else { self.text().map(|text| text as Rc<dyn Measure>) };
        // The pictures that came while the page loaded, before its scripts
        // (which hear of later ones as they come).
        let tab = &self.tabs[index];
        let pictures: Vec<(String, usize, usize)> = (tab.pictures.iter().enumerate())
            .filter_map(|(i, slot)| match slot {
                Slot::Loaded(image) => tab.document.images.get(i).map(|p| (p.source.clone(), image.width, image.height)),
                _ => None,
            })
            .collect();
        let load = self.tabs[index].load.as_mut().expect("loading");
        let (tree, _) = load.whole.take().expect("the page, read");
        // The style sheets, in the order the page links them.
        let mut sheets = Vec::new();
        for (node, href) in css::links(&tree, &env) {
            let Some(address) = load.url.join(&href).map(|u| u.to_string()) else { continue };
            let Some(sheet) = load.sheets.iter_mut().find(|s| s.url == address) else { continue };
            for import in &mut sheet.imports {
                if let Some(taken) = import.sheet.take() {
                    sheets.push((node, taken));
                }
            }
            if let Some(taken) = sheet.sheet.take() {
                sheets.push((node, taken));
            }
        }
        let url = load.url.clone();
        if Scripts::wanted(&tree) && load.status < 400 {
            let mut scripts = start_scripts(tree, &url, &jar, &self.net.loader, &load.scripts, &sheets, env, &pictures, measure);
            load.mark("scripts-ran");
            // A page whose script sends the reader on.
            if let Some(next) = scripts.take_navigation().and_then(|target| Url::parse(&target)) {
                self.restart(index, next);
                return;
            }
            let (document, styles) = render(&scripts.page.borrow().tree, &sheets, &env, reader);
            if let Some(load) = self.tabs[index].load.as_mut() {
                load.mark("styled");
            }
            self.finish(index, document, Some(sheets), styles, Some(Ok(scripts)));
        } else {
            let (document, styles) = render(&tree, &sheets, &env, reader);
            load.mark("styled");
            self.finish(index, document, Some(sheets), styles, Some(Err(tree)));
        }
    }

    /// Loads `next` in place of the page being loaded (one that sends the
    /// reader on).
    fn restart(&mut self, index: usize, next: Url) {
        let uid = self.tabs[index].uid;
        let Some(mut load) = self.tabs[index].load.take() else { return };
        self.net.cancel_load(uid);
        load.redirects += 1;
        if load.redirects > 8 {
            self.tabs[index].load = Some(load);
            self.fail_load(index, message("Too many redirects", &[String::from("The site kept sending Browser elsewhere.")]));
            return;
        }
        load.url = url::unwrap_redirect(next);
        load.status = 0;
        load.headers.clear();
        load.body.clear();
        load.total = None;
        load.complete = false;
        load.head_at = None;
        load.shown_len = 0;
        load.partials = 0;
        load.preview = None;
        load.whole = None;
        load.sheets.clear();
        load.scripts.clear();
        self.request_page(uid, &mut load, None);
        self.tabs[index].load = Some(load);
    }

    /// Shows the page, all in: its document, style sheets and styles, and
    /// its scripts (which have run) or its tree.
    fn finish(&mut self, index: usize, document: Document, sheets: Option<Vec<(dom::NodeId, Sheet)>>, styles: Option<Styles>, page: Option<Result<Scripts, dom::Tree>>) {
        let uid = self.tabs[index].uid;
        let jar = self.saved.jar.clone();
        let Some(load) = self.tabs[index].load.take() else { return };
        // Pages that only send the reader on elsewhere.
        if let Some(refresh) = &document.refresh
            && document.blocks.len() < 4
            && let Some(next) = load.url.join(refresh)
        {
            self.tabs[index].load = Some(load);
            self.restart(index, next);
            return;
        }
        self.net.cancel_load(uid);
        let document = if load.is_html() && document.blocks.is_empty() && document.refresh.is_none() { made_by_scripts(&load.url, document) } else { document };
        let size = downloads::size_text(load.body.len() as u64);
        let kept = if load.cached { " (kept from before)" } else { "" };
        let note = if load.status >= 400 { format!("The server said {} · {size}{kept}", load.status) } else { format!("Done · {size}{kept}") };
        if load.committed {
            self.tabs[index].replace_document(document);
            self.tabs[index].status = note;
        } else {
            self.net.cancel_pictures(uid);
            self.tabs[index].show(Some(load.url.clone()), document, note, load.request.history);
        }
        let tab = &mut self.tabs[index];
        tab.sheets = sheets.unwrap_or_default();
        tab.styles = styles;
        tab.tree = None;
        match page {
            Some(Ok(scripts)) => tab.attach_scripts(scripts, jar),
            Some(Err(tree)) => tab.tree = Some(tree),
            None => {}
        }
        tab.timings.shown = Some((genesis::cycles(), genesis::uptime_ms()));
        if let Some(started) = tab.timings.started {
            let (clock, counter) = elapsed(started);
            genesis::println!(
                "browser-timing: {} shown in {counter} ms ({clock} ms by the clock), {} bytes, {} pictures; {}",
                load.url,
                load.body.len(),
                tab.document.images.len().min(MAX_PICTURES),
                load.marks.join(", ")
            );
        }
        if load.status < 400 {
            let (address, title) = (load.url.to_string(), tab.name());
            self.saved.visited(&address, &title);
        }
        self.request_pictures(index);
        if index == self.current && !self.typing {
            let text = self.tabs[index].url.as_ref().map(ToString::to_string).unwrap_or_default();
            self.address.set_text(&text);
        }
    }

    /// Asks for the pictures on tab `index`'s page that aren't being
    /// fetched yet (those in data: addresses are read at once).
    fn request_pictures(&mut self, index: usize) {
        let uid = self.tabs[index].uid;
        let tab = &mut self.tabs[index];
        for i in 0..tab.pictures.len() {
            if !matches!(tab.pictures[i], Slot::Waiting) {
                continue;
            }
            match tab.picture_address(i) {
                Some(address) => {
                    if !tab.picture_jobs.iter().any(|(_, a)| *a == address) {
                        let job = self.net.submit(Job::get(&address, loader::Kind::Picture { max_width: MAX_PICTURE_WIDTH }, PICTURES_LAST), uid, Route::Picture(address.clone()));
                        tab.picture_jobs.push((job, address));
                    }
                }
                None => {
                    let source = tab.document.images[i].source.clone();
                    tab.pictures[i] = match url::data(&source).map(|bytes| genesis_image::decode(&bytes)) {
                        Some(Ok(image)) if image.width * image.height > 1 => Slot::Loaded(image),
                        _ => Slot::Failed,
                    };
                    tab.pictures_changed = true;
                }
            }
        }
    }

    /// Lays tab `index`'s page out again for the pictures that came (at
    /// most every `PICTURE_LAYOUT_MS`), and tells how long they took once
    /// they're all in. Returns whether it shows differently.
    fn settle_pictures(&mut self, index: usize) -> bool {
        let tab = &mut self.tabs[index];
        let now = genesis::uptime_ms();
        let mut changed = false;
        // (A page that takes long to lay out waits longer between, so the
        // window stays quick to answer while its pictures come.)
        let every = PICTURE_LAYOUT_MS.max(tab.layout_ms * 3);
        if tab.pictures_changed && (now.saturating_sub(tab.pictures_laid_out) >= every || tab.picture_jobs.is_empty()) {
            tab.pictures_changed = false;
            tab.pictures_laid_out = now;
            tab.laid_out = 0;
            changed = true;
        }
        if tab.load.is_none() && tab.picture_jobs.is_empty() && !tab.timings.reported && tab.timings.shown.is_some() {
            tab.timings.reported = true;
            if let Some(started) = tab.timings.started
                && !tab.pictures.is_empty()
            {
                let (clock, counter) = elapsed(started);
                let loaded = tab.pictures.iter().filter(|s| matches!(s, Slot::Loaded(_))).count();
                genesis::println!("browser-timing: pictures {loaded} of {} done at {counter} ms ({clock} ms by the clock)", tab.pictures.len().min(MAX_PICTURES));
                if loaded > 0 {
                    tab.status = format!("{} · {loaded} pictures in {}", tab.status, seconds_text(counter));
                    changed = true;
                }
            }
        }
        changed
    }

    /// The page a new tab shows: search boxes, the bookmarks and the pages
    /// visited lately, and some sites to try.
    fn new_tab_page(&self) -> String {
        let mut html = String::from(NEW_TAB_TOP);
        let bookmarks = &self.saved.bookmarks;
        if !bookmarks.is_empty() {
            html.push_str("<h3>Bookmarks</h3>");
            html.push_str(&page_list(&bookmarks[..bookmarks.len().min(NEW_TAB_BOOKMARKS)], None));
            if bookmarks.len() > NEW_TAB_BOOKMARKS {
                html.push_str("<p><a href=\"genesis://bookmarks\">All your bookmarks</a></p>");
            }
        }
        let history = &self.saved.history;
        if !history.is_empty() {
            html.push_str("<h3>Visited lately</h3>");
            html.push_str(&page_list(&history[..history.len().min(NEW_TAB_RECENT)], None));
            html.push_str("<p><a href=\"genesis://history\">All the pages you've visited</a> (Ctrl+H)</p>");
        }
        html.push_str(NEW_TAB_REST);
        html
    }

    /// One of Browser's own pages, after doing what its address asks (such
    /// as clearing the history). Returns its address without the action,
    /// and the page.
    fn internal_page(&mut self, url: &Url) -> (Url, String) {
        let action = url.path.trim_start_matches('/');
        match url.authority.as_str() {
            "history" => {
                if action == "clear" {
                    self.saved.clear_history();
                }
                let mut html = String::from("<title>History</title><h1>History</h1>");
                if self.saved.history.is_empty() {
                    html.push_str("<p>No pages visited yet, or the history has been cleared.</p>");
                } else {
                    html.push_str("<p>The pages you've visited, newest first. Browser keeps them in /data/Browser on your GENESIS drive (encrypted, if your files are). <a href=\"genesis://history/clear\">Clear the history</a>, or see the <a href=\"genesis://cookies\">cookies</a> sites have left and the <a href=\"genesis://cache\">files kept</a> to load pages faster.</p>");
                    html.push_str(&page_list(&self.saved.history, None));
                }
                (internal("history", ""), html)
            }
            "bookmarks" => {
                if let Some(target) = action.strip_prefix("remove?") {
                    self.saved.remove_bookmark(&url::decode_query(target));
                }
                let mut html = String::from("<title>Bookmarks</title><h1>Bookmarks</h1>");
                if self.saved.bookmarks.is_empty() {
                    html.push_str("<p>None yet. To bookmark a page, click the star beside the address, or press Ctrl+D.</p>");
                } else {
                    html.push_str("<p>The new tab page lists them too. To add one, click the star beside the address, or press Ctrl+D.</p>");
                    html.push_str(&page_list(&self.saved.bookmarks, Some("genesis://bookmarks/remove?")));
                }
                (internal("bookmarks", ""), html)
            }
            "cookies" => {
                if action == "clear" {
                    self.saved.clear_cookies();
                } else if let Some(site) = action.strip_prefix("remove?") {
                    self.saved.remove_cookies(&url::decode_query(site));
                }
                let mut html = String::from("<title>Cookies</title><h1>Cookies</h1>");
                let sites = self.saved.jar.borrow().sites();
                if sites.is_empty() {
                    html.push_str("<p>No site has left any cookies.</p>");
                } else {
                    html.push_str("<p>Sites keep cookies to remember you: that you're signed in, what's in your basket, your settings. Browser sends each site only its own, and only with its pages: never with pictures from other sites, which is how sites follow people around. Cookies meant to last are kept in /data/Browser (encrypted, if your files are); the rest go when Browser closes. <a href=\"genesis://cookies/clear\">Clear all cookies</a></p><ul>");
                    for (site, count) in sites {
                        let plural = if count == 1 { "cookie" } else { "cookies" };
                        html.push_str(&format!("<li>{} <i>{count} {plural}</i> (<a href=\"genesis://cookies/remove?{}\">remove</a>)</li>", escape(&site), url::encode_query(&site)));
                    }
                    html.push_str("</ul>");
                }
                (internal("cookies", ""), html)
            }
            "cache" => {
                let cleared = (action == "clear").then(|| self.net.loader.clear_cache());
                let (memory, memory_bytes, disk, disk_bytes) = self.net.loader.cache_size();
                let mut html = String::from("<title>Cache</title><h1>Files kept</h1>");
                if let Some(count) = cleared {
                    html.push_str(&format!("<p>Cleared {count} files.</p>"));
                }
                html.push_str(&format!(
                    "<p>Browser keeps pages' files (style sheets, scripts, pictures) for as long as their sites say they stay good, so pages come faster the next time; for those that may have changed, it asks the site, which answers in a few bytes if they haven't. {disk} files, {}, are kept in /data/Browser/cache (at most 64 MB), and {memory}, {}, in memory.</p><p><a href=\"genesis://cache/clear\">Clear them</a></p>",
                    downloads::size_text(disk_bytes),
                    downloads::size_text(memory_bytes as u64)
                ));
                (internal("cache", ""), html)
            }
            "downloads" => {
                if action == "clear" {
                    self.downloads.clear();
                } else if let Some(n) = action.strip_prefix("stop?").and_then(|n| n.parse::<usize>().ok())
                    && let Some(download) = self.downloads.list.get_mut(n)
                    && download.state == downloads::State::Going
                {
                    download.state = downloads::State::Stopped;
                    download.finished = Some(genesis::uptime_ms());
                    let job = download.job;
                    self.net.cancel(job);
                }
                self.downloads.changed = false;
                (internal("downloads", ""), self.downloads.page())
            }
            "console" => {
                let (page, lines) = &self.console;
                let mut html = format!("<title>Console</title><h1>Console</h1><p>What the scripts on {} logged, and their errors, oldest first.</p>", escape(page));
                match lines {
                    None => html.push_str("<p>That page has no scripts, or they didn't run.</p>"),
                    Some(lines) if lines.is_empty() => html.push_str("<p>Its scripts ran without logging anything.</p>"),
                    Some(lines) => {
                        html.push_str("<pre>");
                        for line in lines {
                            html.push_str(&escape(line));
                            html.push('\n');
                        }
                        html.push_str("</pre>");
                    }
                }
                (internal("console", ""), html)
            }
            name => {
                let html = format!(
                    "<title>Not found</title><h1>No such page</h1><p>Browser has no page called genesis://{}. It has genesis://history, genesis://bookmarks, genesis://cookies, genesis://downloads and genesis://cache.</p>",
                    escape(name)
                );
                (url.clone(), html)
            }
        }
    }

    /// Opens `target` in a new tab behind this one (it loads at once).
    fn open_behind(&mut self, target: Url) {
        if self.tabs.len() >= MAX_TABS {
            self.tab().status = format!("That's the most tabs Browser keeps open ({MAX_TABS}): close one first");
            return;
        }
        let host = if target.scheme == INTERNAL { target.to_string() } else { target.host().to_string() };
        let from = self.tabs[self.current].url.clone();
        let uid = self.new_uid();
        self.tabs.insert(self.current + 1, Tab::new(uid, Some(target), from));
        self.tab().status = format!("Opened {host} in a new tab (Ctrl+Tab goes to it)");
    }

    /// Goes to Browser's own page `name`: in the tab showing it already, if
    /// there's one, else in a new tab.
    fn open_internal(&mut self, name: &str) {
        let showing = self.tabs.iter().position(|t| t.url.as_ref().is_some_and(|u| u.scheme == INTERNAL && u.authority == name));
        match showing {
            Some(index) => {
                self.switch_to(index);
                self.tab().reload();
            }
            None => self.open_tab(Some(internal(name, ""))),
        }
    }

    /// Bookmarks the page shown, or takes its bookmark away.
    fn toggle_bookmark(&mut self) {
        let tab = &self.tabs[self.current];
        let Some(url) = tab.url.clone().filter(|url| url.scheme != INTERNAL) else {
            self.tab().status = String::from("Only pages from the web can be bookmarked");
            return;
        };
        let title = tab.name();
        let bookmarked = self.saved.toggle_bookmark(&url.to_string(), &title);
        self.tab().status = String::from(if bookmarked { "Bookmarked: it's on the new tab page now" } else { "Took the bookmark away" });
    }

    /// Goes where `typed` says, in this tab.
    fn go_typed(&mut self, typed: &str) {
        let target = typed_target(typed);
        self.tab().go(target, None, None);
        self.typing = false;
        self.ui.focus(PAGE);
    }

    /// Finds the find bar's words on the page again, if they or the page
    /// changed; a new search goes to the first match from where the page
    /// is scrolled to.
    fn update_matches(&mut self) {
        let query = self.find.field.text().to_ascii_lowercase();
        let tab = &self.tabs[self.current];
        let key = (query.clone(), self.current, tab.laid_out, tab.page.pieces.len());
        if self.find.found_for.as_ref() == Some(&key) {
            return;
        }
        let new_words = self.find.found_for.as_ref().is_none_or(|(words, ..)| *words != query);
        let matches = &mut self.find.matches;
        matches.clear();
        if !query.is_empty() {
            for (i, piece) in tab.page.pieces.iter().enumerate() {
                let text = piece.text.to_ascii_lowercase();
                let mut from = 0;
                while let Some(at) = text[from..].find(query.as_str()) {
                    matches.push((i, from + at, from + at + query.len()));
                    from += at + query.len();
                }
            }
        }
        self.find.found_for = Some(key);
        if new_words {
            let top = tab.scroll;
            self.find.current = self.find.matches.iter().position(|&(piece, ..)| tab.page.pieces[piece].y >= top).unwrap_or(0);
            self.show_match();
        } else {
            self.find.current = self.find.current.min(self.find.matches.len().saturating_sub(1));
        }
    }

    /// Scrolls the match gone to into view, if it isn't.
    fn show_match(&mut self) {
        let view = self.page_rect().h;
        let Some(&(piece, ..)) = self.find.matches.get(self.find.current) else { return };
        let tab = &mut self.tabs[self.current];
        let y = tab.page.pieces[piece].y;
        if y < tab.aim + 70 || y > tab.aim + view - 50 {
            tab.aim = (y - view / 3).clamp(0, tab.max_scroll(view));
        }
    }

    /// Goes to the next match (or the one before).
    fn step_match(&mut self, forward: bool) {
        let count = self.find.matches.len();
        if count > 0 {
            self.find.current = if forward { (self.find.current + 1) % count } else { (self.find.current + count - 1) % count };
            self.show_match();
        }
        self.redraw = true;
    }

    fn open_find(&mut self) {
        self.find.open = true;
        self.find.found_for = None;
        self.ui.focus(FIND_FIELD);
        self.find.field.buffer.select_all();
    }

    fn close_find(&mut self) {
        self.find.open = false;
        self.find.matches.clear();
        self.find.found_for = None;
        self.ui.focus(PAGE);
        self.redraw = true;
    }

    /// What the mouse does to the tab strip and the page itself.
    fn handle(&mut self, event: Event) {
        let page = self.page_rect();
        let overlays = self.overlays.clone();
        let on_page = |x: i32, y: i32| page.contains((x, y)) && x < page.right() - SCROLLBAR && !overlays.iter().any(|o| o.contains((x, y)));
        match event {
            Event::Scroll(rows) => {
                // A box under the pointer that scrolls takes the wheel
                // first, until it can go no further.
                let (x, y) = self.mouse;
                let tab = &mut self.tabs[self.current];
                if !(on_page(x, y) && tab.page.scroll_at(x, y - page.y + tab.scroll, 0, rows * 48)) {
                    self.scroll_by(rows * 48);
                }
            }
            Event::MouseMove { x, y } => {
                self.mouse = (x, y);
                let tab = &mut self.tabs[self.current];
                tab.hovered = if on_page(x, y) { layout::link_at(&tab.page, x, y - page.y + tab.scroll) } else { None };
                let over = if on_page(x, y) { layout::node_at(&tab.page, x, y - page.y + tab.scroll) } else { None };
                tab.hover(over);
            }
            // Full screen: the video's controls take every click.
            Event::MouseDown { x, y } if self.fullscreen_video().is_some() => {
                self.media_click(x, y);
            }
            Event::MouseDown { x, y } if y < TABS => {
                if self.new_tab.contains((x, y)) {
                    self.open_tab(None);
                } else if let Some(i) = self.tab_rects.iter().position(|(_, close)| close.contains((x, y))) {
                    self.close_tab(i);
                } else if let Some(i) = self.tab_rects.iter().position(|(rect, _)| rect.contains((x, y))) {
                    self.switch_to(i);
                }
            }
            Event::MouseDown { x, y } if overlays.iter().any(|o| o.contains((x, y))) => {
                // A suggestion under the address bar (the find bar's
                // controls look after themselves).
                if let Some(i) = self.suggestion_rects.iter().position(|row| row.contains((x, y))) {
                    let address = self.suggestions[i].url.clone();
                    self.go_typed(&address);
                }
            }
            Event::MouseDown { x, y } if on_page(x, y) => {
                self.ui.focus(PAGE);
                if let Some(scripts) = &mut self.tabs[self.current].scripts {
                    scripts.media_user_activation();
                }
                if self.media_click(x, y) {
                    return;
                }
                let tab = &mut self.tabs[self.current];
                let (x, y) = (x, y - page.y + tab.scroll);
                let link = layout::link_at(&tab.page, x, y).map(|link| tab.document.links[link].clone());
                tab.press(layout::node_at(&tab.page, x, y));
                // The page's scripts hear of the click first, and may stop
                // it (or go elsewhere themselves).
                if !tab.fire(layout::node_at(&tab.page, x, y), "click") || tab.pending.is_some() {
                    return;
                }
                let Some(href) = link else { return };
                let trimmed = href.trim();
                if trimmed.len() >= 11 && trimmed[..11].eq_ignore_ascii_case("javascript:") {
                    match &mut tab.scripts {
                        Some(scripts) => {
                            scripts.run_code(&percent_decode(&trimmed[11..]));
                            tab.after_scripts();
                        }
                        None => tab.status = String::from("That link needs the page's scripts, which didn't run"),
                    }
                    return;
                }
                // A place on this page.
                if trimmed.starts_with('#') {
                    return;
                }
                match link_target(tab.base(), &href) {
                    // Ctrl+click: in a new tab, behind this one.
                    Some(target) if genesis::gui::click_modifiers().ctrl => self.open_behind(target),
                    Some(target) => tab.go(Some(target), None, tab.url.clone()),
                    None => tab.status = format!("Browser can't follow {href}"),
                }
            }
            Event::MouseDown { x, y } if x >= page.right() - SCROLLBAR && page.contains((x, y)) => {
                // Clicking the scrollbar jumps there.
                let fraction = (y - page.y) as f32 / page.h.max(1) as f32;
                let tab = self.tab();
                tab.scroll = ((tab.page.height as f32 * fraction) as i32 - page.h / 2).clamp(0, tab.max_scroll(page.h));
                tab.aim = tab.scroll;
            }
            Event::Resize { .. } => self.tab().laid_out = 0,
            _ => {}
        }
    }

    /// The keys that work anywhere: tabs, the address bar, reloading, going
    /// back and forward.
    fn shortcuts(&mut self) {
        if let Some(key) = self.ui.key()
            && key.ctrl
            && key.code == keys::TAB
            && self.ui.take_key(keys::TAB)
        {
            let count = self.tabs.len();
            let next = if key.shift { (self.current + count - 1) % count } else { (self.current + 1) % count };
            self.switch_to(next);
        }
        if self.ui.shortcut(b't') {
            self.open_tab(None);
        }
        if self.ui.shortcut(b'w') {
            self.close_tab(self.current);
        }
        if self.ui.shortcut(b'l') {
            self.ui.focus(ADDRESS);
            self.address.buffer.select_all();
        }
        if self.ui.shortcut(b'r') {
            self.tab().reload();
        }
        if self.ui.shortcut(b'f') {
            self.open_find();
        }
        if self.ui.shortcut(b'd') {
            self.toggle_bookmark();
        }
        if self.ui.shortcut(b'h') {
            self.open_tab(Some(internal("history", "")));
        }
        if let Some(key) = self.ui.key()
            && key.alt
            && (key.code == b'r' || key.code == b'R')
            && self.ui.take_key(key.code)
        {
            self.tab().toggle_reader();
        }
        // Ctrl+Shift+P: how long drawing has taken, in the status bar and
        // the terminal.
        if self.ui.key().is_some_and(|key| key.shift) && self.ui.shortcut(b'p') {
            let report = self.timing.report();
            genesis::println!("Browser drawing: {report}");
            self.tab().status = report;
        }
        // Ctrl+Shift+Y: the downloads (Ctrl+J is the console here).
        if self.ui.key().is_some_and(|key| key.shift) && self.ui.shortcut(b'y') {
            self.open_internal("downloads");
        }
        if self.ui.shortcut(b'j') {
            let tab = &self.tabs[self.current];
            let lines = tab.scripts.as_ref().map(|scripts| scripts.page.borrow().console.clone());
            self.console = (tab.name(), lines);
            self.open_tab(Some(internal("console", "")));
        }
        // Esc: away with the suggestions, or the find bar; else stop
        // loading.
        if self.ui.take_key(keys::ESCAPE) {
            if self.fullscreen_video().is_some() {
                let tab = &mut self.tabs[self.current];
                if let Some(scripts) = &mut tab.scripts {
                    scripts.exit_fullscreen();
                }
                tab.after_scripts();
            } else if self.typing && self.ui.focused() == Some(ADDRESS) {
                self.typing = false;
            } else if self.find.open {
                self.close_find();
            } else if self.tabs[self.current].loading() {
                self.tab().pending = None;
                self.stop(self.current, true);
            }
        }
        // Enter in the find bar goes to the next match (Shift+Enter, the
        // one before).
        if self.find.open
            && self.ui.focused() == Some(FIND_FIELD)
            && let Some(key) = self.ui.key()
            && key.code == keys::ENTER
            && self.ui.take_key(keys::ENTER)
        {
            self.step_match(!key.shift);
        }
        // (Each key is taken once it's acted on: the window is drawn again
        // after a page loads, and the key mustn't act twice.)
        if let Some(key) = self.ui.key()
            && key.alt
        {
            if self.ui.take_key(keys::LEFT) {
                self.tab().go_back();
            } else if self.ui.take_key(keys::RIGHT) {
                self.tab().go_forward();
            }
        }
        // Keys for the page itself, when it has the keyboard (not the
        // address bar or one of the page's boxes).
        if matches!(self.ui.focused(), None | Some(PAGE)) {
            let view = self.page_rect().h - 60;
            let height = self.tabs[self.current].page.height;
            for (code, pixels) in [(keys::DOWN, 48), (keys::UP, -48), (keys::PAGE_DOWN, view), (b' ', view), (keys::PAGE_UP, -view), (keys::HOME, -height), (keys::END, height)] {
                if self.ui.take_key(code) {
                    self.scroll_by(pixels);
                }
            }
            if self.ui.take_key(keys::BACKSPACE) {
                self.tab().go_back();
            }
        }
    }

    /// Draws the window; again at once if that changed something (a new
    /// word to find, say), so it shows.
    fn draw(&mut self) {
        let start = genesis::cycles();
        self.paint();
        if self.redraw {
            self.redraw = false;
            self.ui.forget_event();
            self.paint();
        }
        let took = genesis::cycles() - start;
        self.timing.frames += 1;
        self.timing.total += took;
        self.timing.longest = self.timing.longest.max(took);
        self.drawn_at = genesis::uptime_ms();
    }

    fn paint(&mut self) {
        // What was drawn over the page last time: the page's own boxes and
        // buttons under it don't take clicks.
        let covered = core::mem::take(&mut self.overlays);
        self.suggestion_rects.clear();
        self.shortcuts();
        let p = self.ui.palette();
        let (width, height) = (self.ui.width(), self.ui.height());
        let page = self.page_rect();
        let current = self.current;

        // The page, laid out for the window's width.
        let text = if self.tabs[current].laid_out != width && self.tabs[current].styles.is_some() { self.text() } else { None };
        let tab = &mut self.tabs[current];
        if tab.laid_out != width {
            let started = genesis::cycles();
            let pictures = &tab.pictures;
            let shown = |i: usize| match pictures.get(i) {
                Some(Slot::Loaded(image)) => Shown::Loaded(image.width, image.height),
                Some(Slot::Waiting) => Shown::Waiting,
                _ => Shown::Failed,
            };
            // As boxes, in the page's own layout (its text measured in
            // Genesis's fonts, if they could be read); or as a reader view.
            let boxed = tab.styles.as_ref().and_then(|styles| {
                let laid = |tree: &dom::Tree| match &text {
                    Some(measure) => boxes::layout_with(tree, styles, &tab.document, (width - SCROLLBAR) as f32, &**measure, &shown),
                    None => boxes::layout(tree, styles, &tab.document, width - SCROLLBAR, &shown),
                };
                match (&tab.scripts, &tab.tree) {
                    (Some(scripts), _) => Some(laid(&scripts.page.borrow().tree)),
                    (None, Some(tree)) => Some(laid(tree)),
                    (None, None) => None,
                }
            });
            tab.text = boxed.is_some() && text.is_some();
            // (Boxes that were scrolled stay scrolled.)
            let old = core::mem::replace(&mut tab.page, boxed.unwrap_or_else(|| layout::layout(&tab.document, width - SCROLLBAR, &shown)));
            tab.page.keep_scrolls(&old);
            tab.laid_out = width;
            let dark = p.text.0 as u32 + p.text.1 as u32 + p.text.2 as u32 > 384;
            tab.env = Env { width: (width - SCROLLBAR) as f32, height: page.h as f32, dark };
            if let Some(scripts) = &tab.scripts {
                scripts.page.borrow_mut().size = (width - SCROLLBAR, page.h);
            }
            tab.scroll = tab.scroll.clamp(0, tab.max_scroll(page.h));
            tab.aim = tab.aim.clamp(0, tab.max_scroll(page.h));
            self.timing.layouts += 1;
            self.timing.layout += genesis::cycles() - started;
            let took = (genesis::cycles() - started) / 2_688_000;
            tab.layout_ms = took;
            if took >= 100 {
                genesis::println!("browser-timing: laid out {} pieces in {took} ms", tab.page.pieces.len());
            }
        }
        // The page's scripts see the window, how far it's scrolled and the
        // boxes scrolled (and may ask for a scroll, or hear of boxes
        // resized or come into view); fixed and sticky boxes go where the
        // scroll puts them.
        let tab = &mut self.tabs[current];
        let wanted = match &mut tab.scripts {
            Some(scripts) => scripts.sync_view(&mut tab.page, tab.env, tab.scroll),
            None => None,
        };
        if let Some(y) = wanted {
            tab.scroll = y.clamp(0, tab.max_scroll(page.h));
            tab.aim = tab.scroll;
        }
        if tab.scripts.as_mut().is_some_and(|scripts| scripts.observe()) && tab.after_scripts() {
            self.redraw = true;
        }
        let tab = &mut self.tabs[current];
        tab.page.set_scroll(tab.scroll);
        if self.find.open {
            self.update_matches();
        }
        let tab = &mut self.tabs[current];
        let max_scroll = tab.max_scroll(page.h);
        // A page with style sheets is drawn in its own colours (white and
        // black unless it says), as other browsers draw it; others in
        // Genesis's.
        let styled = tab.document.styled;
        // Its text drawn in Genesis's fonts, if it was laid out in them.
        let text = if tab.text { self.text.clone() } else { None };
        let rgb = |value: u32| Color((value >> 16) as u8, (value >> 8) as u8, value as u8);
        let page_background = if styled { rgb(tab.document.background.unwrap_or(0xFFFFFF)) } else { p.card };
        let page_text = if styled { rgb(tab.document.color.unwrap_or(0x000000)) } else { p.text };
        let faint = if styled { page_text.mix(page_background, 110) } else { p.text_secondary };
        let link_color = if styled { Color(0, 0, 238) } else { p.accent };
        let panel = if styled { page_background.mix(page_text, 16) } else { p.field };
        let line = if styled { page_background.mix(page_text, 60) } else { p.stroke };
        // The pictures in view, at the sizes they're shown (over the page's
        // colour, for any see-through parts).
        let top = page.y - tab.scroll;
        for placed in &tab.page.images {
            let y = top + placed.y;
            if y + placed.height < page.y || y > page.bottom() {
                // Far out of view (a screen or more): its scaled copy goes,
                // to keep memory for what's shown.
                if y + placed.height < page.y - page.h || y > page.bottom() + page.h {
                    tab.scaled[placed.index] = None;
                }
                continue;
            }
            if let Some(Slot::Loaded(image)) = tab.pictures.get(placed.index) {
                let fresh = tab.scaled[placed.index].as_ref().is_some_and(|(w, h, _)| (*w, *h) == (placed.width, placed.height));
                if !fresh {
                    let pixels = image.resized(placed.width as usize, placed.height as usize).over(page_background.pixel());
                    tab.scaled[placed.index] = Some((placed.width, placed.height, pixels));
                }
            }
        }
        self.ui.clear(p.card);
        let window = self.ui.window();
        if styled {
            window.fill_rect(page.x, page.y, page.w, page.h, page_background);
        }
        window.set_clip(page.x, page.y, page.w, page.h);
        // The page's videos (and audios' controls), drawn in their layers.
        let media_boxes = {
            let tab = &self.tabs[current];
            if tab.scripts.is_some() { self.media_boxes() } else { Vec::new() }
        };
        let tab = &mut self.tabs[current];
        let window = self.ui.window();
        window.set_clip(page.x, page.y, page.w, page.h);
        // The page's layers, in the order CSS paints them (later ones over
        // earlier ones: positioned boxes, z-index), each cut off where its
        // boxes cut it off (`overflow`).
        for (layer_index, layer) in tab.page.layers.iter().enumerate() {
            match layer.clip {
                Some(clip) => {
                    let (x0, y0) = (clip.x.max(page.x), (top + clip.y).max(page.y));
                    let (x1, y1) = ((clip.x + clip.width).min(page.right()), (top + clip.y + clip.height).min(page.bottom()));
                    if x1 <= x0 || y1 <= y0 {
                        continue;
                    }
                    window.set_clip(x0, y0, x1 - x0, y1 - y0);
                }
                None => window.set_clip(page.x, page.y, page.w, page.h),
            }
            for decoration in &tab.page.decorations[layer.decorations.clone()] {
                match *decoration {
                    Decoration::Rule { x, y, width } => window.fill_rect(x, top + y, width, 1, line),
                    Decoration::Bar { x, y, height } => window.fill_rect(x, top + y, 3, height, if styled { line } else { p.stroke_strong }),
                    Decoration::Panel { x, y, width, height } => window.fill_round_rect(x, top + y, width, height, 6, panel),
                    Decoration::Fill { x, y, width, height, color, radius, alpha } => {
                        if styled && top + y < page.bottom() && top + y + height > page.y {
                            if alpha < 250 {
                                // See-through: blended over what's behind.
                                window.blend_rect(x, top + y, width, height, rgb(color), alpha);
                            } else if radius > 0 {
                                window.fill_round_rect(x, top + y, width, height, radius, rgb(color));
                            } else {
                                window.fill_rect(x, top + y, width, height, rgb(color));
                            }
                        }
                    }
                }
            }
            for placed in &tab.page.images[layer.images.clone()] {
                let y = top + placed.y;
                if y + placed.height < page.y || y > page.bottom() {
                    continue;
                }
                match &tab.scaled[placed.index] {
                    Some((w, h, pixels)) if !placed.waiting && (*w, *h) == (placed.width, placed.height) => {
                        window.draw_pixels(placed.x, y, *w as usize, *h as usize, pixels);
                    }
                    _ => window.fill_round_rect(placed.x, y, placed.width, placed.height, 6, p.field),
                }
            }
            for &(_, e, video, controls, layer_of, r) in &media_boxes {
                if layer_of as usize != layer_index || r.y + r.h < page.y || r.y > page.bottom() {
                    continue;
                }
                if video {
                    window.fill_rect(r.x, r.y, r.w, r.h, Color(0, 0, 0));
                    if let Some((pixels, w, h)) = tab.players.picture(e, r.w.max(1) as usize, r.h.max(1) as usize) {
                        window.draw_pixels(r.x + (r.w - w as i32) / 2, r.y + (r.h - h as i32) / 2, w, h, pixels);
                    }
                }
                if controls && let Some(scripts) = &tab.scripts {
                    let host = scripts.media();
                    player::draw_controls(window, &host.media, e, r.x, r.y, r.w, r.h, video);
                }
            }
            // What the find bar found: all of it, and the one gone to
            // brighter.
            if self.find.open {
                for (n, &(index, start, end)) in self.find.matches.iter().enumerate() {
                    if !layer.pieces.contains(&index) {
                        continue;
                    }
                    let piece = &tab.page.pieces[index];
                    let y = top + piece.y;
                    if y + piece.height < page.y || y > page.bottom() {
                        continue;
                    }
                    let (x, w) = match &text {
                        Some(measure) => {
                            let before = measure.width(&piece.text[..start], &piece.spec);
                            (piece.x + before as i32, (measure.width(&piece.text[..end], &piece.spec) - before) as i32)
                        }
                        None => {
                            let face = piece.font.face();
                            (piece.x + face.width(&piece.text[..start]) as i32, face.width(&piece.text[start..end]) as i32)
                        }
                    };
                    let (color, amount) = if n == self.find.current { (Color(255, 150, 0), 200) } else { (Color(255, 214, 10), 120) };
                    window.blend_rect(x - 1, y, w + 2, piece.height - 2, color, amount);
                }
            }
            for piece in &tab.page.pieces[layer.pieces.clone()] {
                let y = top + piece.y;
                if y + piece.height < page.y || y > page.bottom() {
                    continue;
                }
                let face = piece.font.face();
                // Where its letters sit (the baseline), and lines under and
                // through them go.
                let (baseline, under, through) = match &text {
                    Some(measure) => {
                        let ascent = measure.metrics(&piece.spec).ascent;
                        let size = piece.spec.size;
                        let baseline = y as f32 + ascent;
                        (baseline, (baseline + (size / 10.0).max(1.0)) as i32, (baseline - size * 0.3) as i32)
                    }
                    None => ((y + face.ascent as i32) as f32, y + face.ascent as i32 + 3, y + face.ascent as i32 * 2 / 3),
                };
                // The page's own colour for it, on a page drawn in its
                // colours.
                let own = piece.color.filter(|_| styled).map(rgb);
                let color = match piece.role {
                    Role::Text => own.unwrap_or(page_text),
                    Role::Faint => own.unwrap_or(faint),
                    Role::Code => {
                        if !styled {
                            window.fill_rect(piece.x - 2, y, piece.width + 4, piece.height - 2, panel);
                        }
                        own.unwrap_or(page_text)
                    }
                    Role::Link(link) => {
                        let color = own.unwrap_or(link_color);
                        if tab.hovered == Some(link) {
                            window.fill_rect(piece.x, under, piece.width, 1, color);
                        }
                        color
                    }
                };
                match &text {
                    Some(measure) => measure.draw(&piece.text, &piece.spec, piece.x * 64, (baseline * 64.0) as i32, |px, py, c| window.blend_pixel(px, py, color, c)),
                    None => {
                        window.draw_text_in(piece.x, y, &piece.text, face, color);
                    }
                }
                if styled && piece.underline {
                    window.fill_rect(piece.x, under, piece.width, 1, color);
                }
                if styled && piece.strike {
                    window.fill_rect(piece.x, through, piece.width, 1, color);
                }
            }
        }
        window.set_clip(page.x, page.y, page.w, page.h);

        // The page's forms: its boxes and buttons work wherever they're
        // wholly in view (partly hidden ones are just drawn).
        let mut send = None;
        let mut pressed = None;
        for (n, placed) in tab.page.fields.clone().into_iter().enumerate() {
            let y = top + placed.y;
            if y + placed.height < page.y || y > page.bottom() {
                continue;
            }
            // (Inside a box that cuts it off: not shown if it's out of it.)
            let clip = tab.page.field_clip(n);
            let inside = clip.is_none_or(|c| placed.x >= c.x && placed.y >= c.y && placed.x + placed.width <= c.x + c.width && placed.y + placed.height <= c.y + c.height);
            if clip.is_some_and(|c| placed.x >= c.x + c.width || placed.x + placed.width <= c.x || placed.y >= c.y + c.height || placed.y + placed.height <= c.y) {
                continue;
            }
            let rect = Rect::new(placed.x, y, placed.width, placed.height);
            let whole = inside && y >= page.y && y + placed.height <= page.bottom() && !covered.iter().any(|&over| overlaps(over, rect));
            let field = &tab.document.fields[placed.field];
            let (id, form) = (FIELD + placed.field as u32, field.form);
            if matches!(field.control, Control::Submit | Control::Button) {
                let label = layout::button_label(field).to_string();
                // A button the page styled (a background or border of its
                // own, drawn with the page's boxes): just its words on
                // that, in its colour and font, as in Chrome. Others look
                // like Genesis's buttons.
                let own = placed
                    .node
                    .filter(|_| styled)
                    .and_then(|node| tab.styles.as_ref()?.get(node))
                    .filter(|s| boxes::page_styled_button(s))
                    .map(|s| (s.color.map(rgb).unwrap_or(page_text), FontSpec { size: s.size, weight: s.weight, italic: s.italic, mono: s.mono }));
                if label.is_empty() {
                    // An icon's button (its words only for screen readers):
                    // the icon isn't drawn, and clicks reach the page's
                    // scripts through its element.
                } else if let Some((color, spec)) = own {
                    let window = self.ui.window();
                    match &text {
                        Some(measure) => {
                            let (w, m) = (measure.width(&label, &spec), measure.metrics(&spec));
                            let x = rect.x as f32 + (rect.w as f32 - w) / 2.0;
                            let baseline = rect.y as f32 + (rect.h as f32 - m.ascent - m.descent) / 2.0 + m.ascent;
                            measure.draw(&label, &spec, (x * 64.0) as i32, (baseline * 64.0) as i32, |px, py, c| window.blend_pixel(px, py, color, c));
                        }
                        None => {
                            let face = &fonts::UI;
                            window.draw_text_in(rect.x + (rect.w - face.width(&label) as i32) / 2, face.centered_top(rect.y, rect.h), &label, face, color);
                        }
                    }
                    if whole && self.ui.area(id, rect) {
                        if field.control == Control::Submit {
                            send = Some((form, Some(placed.field)));
                        } else {
                            pressed = Some(placed.field);
                        }
                    }
                } else if whole {
                    if self.ui.button(id, rect, &label, Style::Normal) {
                        if field.control == Control::Submit {
                            send = Some((form, Some(placed.field)));
                        } else {
                            pressed = Some(placed.field);
                        }
                    }
                } else {
                    let window = self.ui.window();
                    window.fill_round_rect(rect.x, rect.y, rect.w, rect.h, 8, p.field);
                    window.draw_text_in(rect.x + 18, fonts::UI.centered_top(rect.y, rect.h), &label, &fonts::UI, p.text);
                }
            } else if let Some(Some(field_text)) = tab.boxes.get_mut(placed.field) {
                if whole {
                    // (A placeholder in other scripts is drawn in Genesis's
                    // fonts, over the empty box.)
                    let wide = text.as_ref().filter(|_| field_text.text().is_empty() && beyond_desktop_faces(&field_text.placeholder));
                    let hint = if wide.is_some() { core::mem::take(&mut field_text.placeholder) } else { String::new() };
                    if self.ui.text_field(id, rect, field_text).submitted {
                        send = Some((form, None));
                    }
                    if let Some(measure) = wide {
                        let window = self.ui.window();
                        window.set_clip(rect.x + 1, rect.y + 1, rect.w - 2, rect.h - 2);
                        draw_wide_text(window, measure, rect.x + 12, rect.y, rect.h, &hint, rect.w - 24, p.text_tertiary);
                        window.set_clip(page.x, page.y, page.w, page.h);
                        field_text.placeholder = hint;
                    }
                } else {
                    self.ui.window().fill_round_rect(rect.x, rect.y, rect.w, rect.h, 8, p.field);
                }
            }
        }
        // A button for the page's scripts.
        if let Some(field) = pressed {
            if tab.scripts.is_none() {
                tab.status = String::from("That button needs the page's scripts, which didn't run");
            }
            tab.fire(tab.document.fields[field].node, "click");
            self.redraw = true;
        }
        if let Some((form, button)) = send {
            // Enter in a box sends it as its form's first button would.
            let button = button.or_else(|| tab.default_button(form));
            // The page's scripts hear of it first (the button's click, then
            // the form's submit), and may stop it. They may change the page
            // meanwhile: the form and button are found again by element.
            let form_node = tab.document.forms.get(form).and_then(|f| f.node);
            let button_node = button.and_then(|b| tab.document.fields[b].node);
            let go = tab.fire(button_node, "click") && tab.fire(form_node, "submit");
            if go && tab.pending.is_none() {
                let form = form_node.and_then(|n| tab.document.forms.iter().position(|f| f.node == Some(n))).unwrap_or(form);
                let button = button_node.and_then(|n| tab.document.fields.iter().position(|f| f.node == Some(n))).or(button);
                if form < tab.document.forms.len() {
                    tab.submit(form, button);
                }
            }
            self.ui.focus(PAGE);
            self.redraw = true;
        }

        let tab = &self.tabs[current];
        let window = self.ui.window();
        // The scrollbar.
        if tab.page.height > page.h {
            let thumb = (page.h * page.h / tab.page.height).max(32);
            let at = page.y + (page.h - thumb) * tab.scroll / max_scroll.max(1);
            window.fill_round_rect(page.right() - SCROLLBAR + 3, at + 2, SCROLLBAR - 6, thumb - 4, 3, p.stroke_strong);
        }
        window.reset_clip();
        if self.find.open {
            self.find_bar(page);
        }

        self.draw_tabs();

        // The toolbar.
        let window = self.ui.window();
        window.fill_rect(0, TOP - 1, width, 1, p.stroke);
        let tab = &self.tabs[current];
        let loading = tab.loading();
        // How far the page has come: a bar along the toolbar's foot (a
        // stretch going to and fro when there's no telling how far).
        if loading {
            match tab.load.as_ref().and_then(Load::fraction) {
                Some(fraction) => window.fill_rect(0, TOP - 2, ((width as f32) * fraction.max(0.04)) as i32, 2, p.accent),
                None => {
                    let span = width / 4;
                    let phase = (genesis::uptime_ms() / 4) as i32 % ((width + span) * 2);
                    let x = if phase < width + span { phase - span } else { 2 * (width + span) - phase - span };
                    let from = x.max(0);
                    window.fill_rect(from, TOP - 2, (x + span).min(width) - from, 2, p.accent);
                }
            }
        }
        let (can_go_back, can_go_forward) = (!tab.back.is_empty(), !tab.forward.is_empty());
        let y = TABS + 8;
        if self.ui.button(BACK, Rect::new(12, y, 40, 36), "←", Style::Quiet) && can_go_back {
            self.tab().go_back();
        }
        if self.ui.button(FORWARD, Rect::new(56, y, 40, 36), "→", Style::Quiet) && can_go_forward {
            self.tab().go_forward();
        }
        // Reload, or Stop while loading.
        if self.ui.button(RELOAD, Rect::new(100, y, 74, 36), if loading { "Stop" } else { "Reload" }, Style::Quiet) {
            if loading {
                self.tab().pending = None;
                self.stop(current, true);
            } else {
                self.tab().reload();
            }
        }
        let address = Rect::new(182, y, (width - 182 - 12 - 60 - 8 - 44 - 86).max(80), 36);
        let field = self.ui.text_field(ADDRESS, address, &mut self.address);
        if field.changed {
            self.typing = true;
            self.suggestions = self.saved.suggestions(self.address.text());
            self.picked = None;
        }
        // The star: bookmarks the page (filled when it is).
        let star = Rect::new(address.right() + 6, y, 38, 36);
        if self.ui.button(STAR, star, "", Style::Quiet) {
            self.toggle_bookmark();
            self.redraw = true;
        }
        let bookmarked = self.tabs[current].url.as_ref().is_some_and(|url| self.saved.is_bookmarked(&url.to_string()));
        let color = if bookmarked { p.accent } else { p.text_secondary };
        draw_star(self.ui.window(), star.x + star.w / 2, star.y + star.h / 2 + 1, 9.0, bookmarked, color);
        // Reader view, or the page's own layout.
        let reading = self.tabs[current].reader;
        if self.ui.button(READER, Rect::new(star.right() + 4, y, 78, 36), if reading { "Layout" } else { "Reader" }, Style::Quiet) {
            self.tab().toggle_reader();
            self.redraw = true;
        }
        let go = self.ui.button(GO, Rect::new(width - 12 - 60, y, 60, 36), "Go", Style::Primary);
        let suggesting = self.typing && self.ui.focused() == Some(ADDRESS) && !self.suggestions.is_empty();
        if suggesting {
            let count = self.suggestions.len();
            if self.ui.take_key(keys::DOWN) {
                self.picked = Some(self.picked.map_or(0, |i| (i + 1).min(count - 1)));
            }
            if self.ui.take_key(keys::UP) {
                self.picked = self.picked.and_then(|i| i.checked_sub(1));
            }
        }
        if field.submitted || go {
            let picked = self.picked.filter(|_| suggesting).and_then(|i| self.suggestions.get(i)).map(|entry| entry.url.clone());
            let typed = picked.unwrap_or_else(|| self.address.text().trim().to_string());
            if !typed.is_empty() {
                self.go_typed(&typed);
            }
        }
        if self.typing && self.ui.focused() == Some(ADDRESS) && !self.suggestions.is_empty() {
            self.draw_suggestions(address);
        }

        // The status bar: where a link goes, or how loading is going.
        let tab = &self.tabs[current];
        let bar = height - STATUS_BAR;
        let (waiting, pictures) = tab.picture_counts();
        let status = match tab.hovered {
            Some(link) => {
                let href = &tab.document.links[link];
                tab.base().and_then(|b| b.join(href)).map_or_else(|| href.clone(), |u| u.to_string())
            }
            None if tab.pending.is_some() => String::from("Loading…"),
            None => match &tab.load {
                Some(load) if load.head_at.is_none() => format!("Waiting for {}…", load.url.host()),
                Some(load) if !load.complete => match load.total {
                    Some(total) => format!("Loading {}: {} of {}", load.url.host(), downloads::size_text(load.body.len() as u64), downloads::size_text(total)),
                    None => format!("Loading {}: {}", load.url.host(), downloads::size_text(load.body.len() as u64)),
                },
                Some(load) => {
                    let sheets = load.sheets.iter().filter(|s| !s.done()).count();
                    let scripts = load.scripts.iter().filter(|s| s.text.is_none()).count();
                    format!("Loading {}: {sheets} style sheets and {scripts} scripts to come", load.url.host())
                }
                None if waiting > 0 => format!("{} · Pictures: {} of {}", tab.status, pictures - waiting, pictures),
                None => match self.downloads.summary() {
                    Some(summary) if tab.status.is_empty() || tab.status.starts_with("Downloading") || tab.status.starts_with("Done") => summary,
                    _ => tab.status.clone(),
                },
            },
        };
        let status = genesis::gui::ellipsize(&fonts::CAPTION, &status, (width - 28) as usize);
        let window = self.ui.window();
        window.fill_rect(0, bar, width, STATUS_BAR, p.chrome);
        window.fill_rect(0, bar, width, 1, p.stroke);
        window.draw_text_in(14, fonts::CAPTION.centered_top(bar, STATUS_BAR), &status, &fonts::CAPTION, p.text_secondary);

        let title = match self.tabs[current].document.title.trim() {
            "" => String::from("Browser"),
            page_title => format!("{} – Browser", genesis::gui::ellipsize(&fonts::UI, page_title, 480)),
        };
        if title != self.title {
            self.ui.window().set_title(&title);
            self.title = title;
        }
        // A video full screen goes over everything.
        self.paint_fullscreen();
        let started = genesis::cycles();
        self.ui.present();
        self.timing.present += genesis::cycles() - started;
    }

    /// A video shown full screen: the picture over the whole window, and
    /// its controls.
    fn paint_fullscreen(&mut self) {
        let Some((_, e)) = self.fullscreen_video() else { return };
        let (w, h) = (self.ui.width(), self.ui.height());
        let current = self.current;
        let window = self.ui.window();
        window.reset_clip();
        window.fill_rect(0, 0, w, h, Color(0, 0, 0));
        let tab = &mut self.tabs[current];
        if let Some((pixels, pw, ph)) = tab.players.picture(e, w as usize, h as usize) {
            window.draw_pixels((w - pw as i32) / 2, (h - ph as i32) / 2, pw, ph, pixels);
        }
        if let Some(scripts) = &tab.scripts {
            let host = scripts.media();
            player::draw_controls(window, &host.media, e, 0, 0, w, h, true);
        }
    }

    /// The find bar, at the top right of the page.
    fn find_bar(&mut self, page: Rect) {
        let p = self.ui.palette();
        let width = 430.min(page.w - 24);
        let bar = Rect::new(page.right() - SCROLLBAR - width - 8, page.y + 8, width, 52);
        self.overlays.push(bar);
        self.ui.card(bar);
        let field_w = (width - 16 - 96 - 3 * 40 - 8).max(80);
        if self.ui.text_field(FIND_FIELD, Rect::new(bar.x + 8, bar.y + 8, field_w, 36), &mut self.find.field).changed {
            self.redraw = true;
        }
        let count = match (self.find.field.text().is_empty(), self.find.matches.len()) {
            (true, _) => String::new(),
            (false, 0) => String::from("No matches"),
            (false, n) => format!("{} of {n}", self.find.current + 1),
        };
        self.ui.label(bar.x + 8 + field_w + 10, fonts::UI.centered_top(bar.y, bar.h), &count, p.text_secondary);
        let buttons = bar.right() - 8 - 3 * 40;
        if self.ui.button(FIND_PREVIOUS, Rect::new(buttons, bar.y + 8, 36, 36), "↑", Style::Quiet) {
            self.step_match(false);
        }
        if self.ui.button(FIND_NEXT, Rect::new(buttons + 40, bar.y + 8, 36, 36), "↓", Style::Quiet) {
            self.step_match(true);
        }
        if self.ui.button(FIND_CLOSE, Rect::new(buttons + 80, bar.y + 8, 36, 36), "×", Style::Quiet) {
            self.close_find();
        }
    }

    /// Bookmarks and pages visited that match what's typed, under the
    /// address bar.
    fn draw_suggestions(&mut self, below: Rect) {
        const ROW: i32 = 46;
        let p = self.ui.palette();
        let panel = Rect::new(below.x, below.bottom() + 4, below.w, self.suggestions.len() as i32 * ROW + 8);
        self.overlays.push(panel);
        self.ui.card(panel);
        let mouse = self.mouse;
        for (i, entry) in self.suggestions.iter().enumerate() {
            let row = Rect::new(panel.x + 4, panel.y + 4 + i as i32 * ROW, panel.w - 8, ROW);
            let window = self.ui.window();
            if self.picked == Some(i) || row.contains(mouse) {
                window.fill_round_rect(row.x, row.y, row.w, row.h, 6, p.field);
            }
            let room = (row.w - 24).max(8) as usize;
            let title = genesis::gui::ellipsize(&fonts::UI, &title_or_host(entry), room);
            window.draw_text_in(row.x + 12, row.y + 4, &title, &fonts::UI, p.text);
            let kind = if self.saved.is_bookmarked(&entry.url) { "Bookmark · " } else { "" };
            let address = genesis::gui::ellipsize(&fonts::CAPTION, &format!("{kind}{}", entry.url), room);
            window.draw_text_in(row.x + 12, row.y + 25, &address, &fonts::CAPTION, p.text_secondary);
            self.suggestion_rects.push(row);
        }
    }

    /// The strip of tabs (a spinner on each that's loading), and the
    /// toolbar's background joined to the one shown.
    fn draw_tabs(&mut self) {
        let p = self.ui.palette();
        let width = self.ui.width();
        let names: Vec<(String, bool)> = self.tabs.iter().map(|t| (t.name(), t.loading())).collect();
        let (current, mouse) = (self.current, self.mouse);
        // (Titles in other scripts are drawn in Genesis's fonts, if a page
        // has needed them.)
        let text = self.text.clone();
        let window = self.ui.window();
        window.fill_rect(0, 0, width, TABS, p.layer);
        let plus = 34;
        let tab_w = ((width - 16 - plus - 8) / names.len().max(1) as i32).clamp(56, 240);
        let mut rects = Vec::new();
        let mut x = 8;
        for (i, (name, loading)) in names.iter().enumerate() {
            if x + tab_w > width - plus - 8 {
                break;
            }
            let rect = Rect::new(x, 6, tab_w - 4, TABS - 6);
            let close = Rect::new(rect.right() - 28, rect.y + (rect.h - 22) / 2, 22, 22);
            let background = if i == current {
                // Joined to the toolbar below it.
                window.fill_round_rect(rect.x, rect.y, rect.w, rect.h + 12, 8, p.chrome);
                p.chrome
            } else if rect.contains(mouse) {
                window.fill_round_rect(rect.x, rect.y + 2, rect.w, rect.h - 6, 8, p.card);
                p.card
            } else {
                p.layer
            };
            let color = if i == current { p.text } else { p.text_secondary };
            let mut text_x = rect.x + 14;
            if *loading {
                draw_spinner(window, rect.x + 17, rect.y + rect.h / 2, p.accent, background);
                text_x += 16;
            }
            let text_w = (close.x - text_x - 4).max(8) as usize;
            match &text {
                Some(measure) if beyond_desktop_faces(name) => draw_wide_text(window, measure, text_x, rect.y, rect.h, name, text_w as i32, color),
                _ => {
                    let name = genesis::gui::ellipsize(&fonts::UI, name, text_w);
                    window.draw_text_in(text_x, fonts::UI.centered_top(rect.y, rect.h), &name, &fonts::UI, color);
                }
            }
            if close.contains(mouse) {
                window.fill_round_rect(close.x, close.y, close.w, close.h, 6, p.stroke);
            }
            window.draw_text_in(close.x + 6, fonts::UI.centered_top(close.y, close.h), "×", &fonts::UI, p.text_secondary);
            rects.push((rect, close));
            x += tab_w;
        }
        let new_tab = Rect::new(x + 2, 8, plus - 4, TABS - 12);
        if new_tab.contains(mouse) {
            window.fill_round_rect(new_tab.x, new_tab.y, new_tab.w, new_tab.h, 8, p.card);
        }
        window.draw_text_in(new_tab.x + (new_tab.w - fonts::SUBTITLE.width("+") as i32) / 2, fonts::SUBTITLE.centered_top(new_tab.y, new_tab.h), "+", &fonts::SUBTITLE, p.text_secondary);
        window.fill_rect(0, TABS, width, TOOLBAR - 1, p.chrome);
        self.tab_rects = rects;
        self.new_tab = new_tab;
    }
}

/// Starts fetching the style sheets and scripts a page's `tree` links to
/// that aren't being fetched yet (all at once: the loader takes six at a
/// time to each server).
fn discover(net: &mut Net, uid: u64, load: &mut Load, tree: &dom::Tree, env: &Env) {
    for (_, href) in css::links(tree, env) {
        let count = load.sheets.len() + load.sheets.iter().map(|s| s.imports.len()).sum::<usize>();
        if count >= MAX_SHEETS {
            break;
        }
        let Some(address) = load.url.join(&href).map(|u| u.to_string()) else { continue };
        if load.sheets.iter().any(|s| s.url == address) {
            continue;
        }
        net.submit(Job::get(&address, loader::Kind::Whole { limit: MAX_SHEET_SIZE }, SHEETS_NEXT), uid, Route::Sheet(address.clone()));
        load.sheets.push(SheetLoad { url: address, sheet: None, failed: false, imports: Vec::new() });
    }
    if load.status < 400 && Scripts::wanted(tree) {
        for address in Scripts::sources(tree, &load.url.to_string()) {
            if load.scripts.iter().any(|s| s.url == address) {
                continue;
            }
            net.submit(Job::get(&address, loader::Kind::Whole { limit: script::MAX_SCRIPT_SIZE }, SCRIPTS_NEXT), uid, Route::Script(address.clone()));
            load.scripts.push(ScriptLoad { url: address, text: None });
        }
    }
}
