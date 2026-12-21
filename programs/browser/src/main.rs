//! Browser: reads web pages, over HTTPS (Genesis's own TLS 1.3) or HTTP, in
//! tabs.
//!
//! Pages are shown the way a reader view shows them: their text, headings,
//! lists, links and code, in the desktop's fonts and colours, without
//! style sheets. Pictures (PNG, JPEG, GIF) come in after the page, one by
//! one. Forms work: type in their boxes and press Enter or their button
//! (search boxes, mostly). Type an address, or words to search for, in the
//! bar at the top; it suggests bookmarks and pages visited before as you
//! type.
//!
//! Pages' scripts run, on Genesis's own JavaScript engine (see
//! genesis_web::script): they can change the page, clicks and forms go to
//! them first, and their timers run while the page is shown. Ctrl+J shows
//! what they logged, and their errors.
//!
//! Like other browsers: Ctrl+click opens a link in a new tab, Ctrl+F finds
//! words on the page, the star (or Ctrl+D) bookmarks it, Ctrl+H shows the
//! history, and files that aren't pages are saved in /data/Downloads.
//! Bookmarks and history are kept in /data/Browser (see `saved`).
//!
//!   browser                  a new tab
//!   browser example.com      opens an address

#![no_std]
#![no_main]

extern crate alloc;

mod saved;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use core::cell::RefCell;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use genesis::gui::{Color, fonts, keys};
use genesis::ui::{Rect, Style, TextField, Ui};
use genesis::{Event, Window};
use genesis_image::Image;
use genesis_web::cookies::{self, Context, Jar};
use genesis_web::boxes;
use genesis_web::css::{self, Env, Sheet, Styles};
use genesis_web::fetch::{self as script_fetch, Fetcher, Reply};
use genesis_web::dom;
use genesis_web::form;
use genesis_web::html::{self, Block, Control, Document, Field, Kind, Run};
use genesis_web::http::Response;
use genesis_web::layout::{self, Decoration, Page, Role, Shown};
use genesis_web::script::{self, Scripts};
use genesis_web::url::{self, Url};
use genesis_web::youtube;
use saved::{Entry, Saved};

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
/// Where downloads go, and the most that can come (the network keeps no
/// more of an answer than this).
const DOWNLOADS: &str = "/data/Downloads";
const MAX_DOWNLOAD: usize = 8 << 20;
/// The most bookmarks and recent pages the new tab page lists.
const NEW_TAB_BOOKMARKS: usize = 12;
const NEW_TAB_RECENT: usize = 8;

/// The most style sheets fetched for one page (with those they bring in),
/// and the biggest.
const MAX_SHEETS: usize = 12;
const MAX_SHEET_SIZE: usize = 2 << 20;

/// The most pictures fetched for one page, and the widest kept (bigger
/// ones are shrunk as they arrive).
const MAX_PICTURES: usize = 60;
const MAX_PICTURE_WIDTH: usize = 1400;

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
<h3>Sites that read well</h3>
<p>Pages show as their text, without style sheets, so sites made of text read best. Their scripts run on Genesis's own JavaScript engine, though big sites' scripts mostly need more than it has yet.</p>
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
<li>Alt+Left and Alt+Right go back and forward; Ctrl+R loads the page again.</li>
<li>Ctrl+J shows what the page's scripts logged, and their errors.</li>
<li>Page Up, Page Down, Space and the arrow keys scroll.</li>
</ul>
<p>Files that aren't pages (a PDF, say) are saved in the Downloads folder; open them from Files.</p>"#;

/// What a tab is to load: an address (none for a new tab), a form's
/// answers to send there (a POST), and the page whose link or form asked
/// for it (`None` when typed, or going back): another site's page doesn't
/// get the cookies a site keeps for itself (SameSite).
struct Request {
    url: Option<Url>,
    form: Option<String>,
    from: Option<Url>,
}

/// A tab: its page, and how it got there.
struct Tab {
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
    /// What to load once the window shows it's loading.
    pending: Option<Request>,
    status: String,
    hovered: Option<usize>,
    /// The page's pictures, those still to fetch (and how many there were),
    /// and each one at the size it's shown.
    pictures: Vec<Slot>,
    queue: VecDeque<usize>,
    queued: usize,
    scaled: Vec<Option<(i32, i32, Vec<u32>)>>,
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

struct Browser {
    ui: Ui,
    address: TextField,
    tabs: Vec<Tab>,
    current: usize,
    title: String,
    mouse: (i32, i32),
    /// Where each tab is in the strip, and its close button; and the button
    /// for a new one.
    tab_rects: Vec<(Rect, Rect)>,
    new_tab: Rect,
    saved: Saved,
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
}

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
        title: String::new(),
        mouse: (-1, -1),
        tab_rects: Vec::new(),
        new_tab: Rect::new(0, 0, 0, 0),
        saved: Saved::load(),
        typing: false,
        suggestions: Vec::new(),
        picked: None,
        suggestion_rects: Vec::new(),
        find: Find { open: false, field: TextField::new("Find on the page"), matches: Vec::new(), current: 0, found_for: None },
        overlays: Vec::new(),
        redraw: false,
        console: (String::new(), None),
        timing: Timing::new(),
    };
    let typed = genesis::args().trim();
    browser.open_tab(if typed.is_empty() { None } else { Some(url::from_typed(typed)) });
    browser.draw();
    // An event taken in while gathering pointer movements, still to handle.
    let mut waiting: Option<Event> = None;
    let mut last_glide = genesis::uptime_ms();
    loop {
        if let Some(request) = browser.tab().pending.take() {
            browser.load(request);
            browser.draw();
            continue;
        }
        // While the page glides, pictures are still to come, or the page's
        // scripts are waiting for a timer, do that whenever nothing else is
        // happening.
        let gliding = browser.tab().scroll != browser.tab().aim;
        let busy = gliding || !browser.tab().queue.is_empty() || browser.tab().next_timer.is_some();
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
                    let tab = browser.tab();
                    if tab.run_timers() {
                        browser.draw();
                    } else if !tab.queue.is_empty() {
                        tab.load_next_picture();
                        browser.draw();
                    } else {
                        genesis::sleep(8);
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

/// Runs a page's scripts (fetching those it gives the address of), with
/// Genesis's clock, the cookies, and the network for their requests.
fn start_scripts(tree: dom::Tree, url: &Url, jar: &Rc<RefCell<Jar>>) -> Scripts {
    let mut scripts = Scripts::new(tree, &url.to_string());
    scripts.share_jar(jar.clone());
    scripts.set_fetcher(script_requests(jar.clone(), url.clone()));
    scripts.interp.clock = Box::new(|| genesis::clock() as f64 * 1000.0);
    // (Waiting is only for `await`ing a timer.)
    scripts.interp.wait = Box::new(|ms| genesis::sleep(ms as u64));
    scripts.interp.random ^= genesis::uptime_ms().wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    scripts.run_page(&mut |address| fetch_script(address));
    scripts
}

/// How a page's scripts' requests (`fetch`, `XMLHttpRequest`) are sent:
/// following redirects, with the cookies the rules allow (only those a site
/// marks SameSite=None go with requests from another site's page), keeping
/// those the answers set. (What may be sent at all, and read, is decided
/// in genesis_web::fetch.)
fn script_requests(jar: Rc<RefCell<Jar>>, page: Url) -> Fetcher {
    Box::new(move |request: &script_fetch::Request| {
        let mut url = Url::parse(&request.url).ok_or_else(|| String::from("that isn't a web address"))?;
        let (mut method, mut body, mut headers) = (request.method.clone(), request.body.clone(), request.headers.clone());
        for _ in 0..10 {
            let cross_site = cookies::site(page.host()) != cookies::site(url.host());
            let cookie = if request.credentials { jar.borrow().header(&url, genesis::clock(), Context { cross_site, post: cross_site }) } else { None };
            let named: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
            let raw = genesis::net::send(&url.to_string(), &method, &named, body.as_deref(), cookie.as_deref()).map_err(|e| format!("{} couldn't be reached: {}", url, e.message()))?;
            let response = Response::parse(&raw).ok_or_else(|| format!("{url} didn't answer like a web server"))?;
            if request.credentials {
                let now = genesis::clock();
                let date = response.header("date").and_then(cookies::parse_date);
                let mut lasting = false;
                for (name, value) in &response.headers {
                    if name == "set-cookie" {
                        lasting |= jar.borrow_mut().store(&url, value, now, date);
                    }
                }
                if lasting {
                    saved::save_jar(&jar.borrow());
                }
            }
            if let Some(next) = response.redirect().and_then(|location| url.join(location)) {
                // After a POST, 301, 302 and 303 go on with a GET.
                if matches!(response.status, 301..=303) && !matches!(method.as_str(), "GET" | "HEAD") {
                    method = String::from("GET");
                    body = None;
                    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
                }
                url = next;
                continue;
            }
            return Ok(Reply { status: response.status, status_text: String::new(), headers: response.headers.clone(), body: response.text(), url: url.to_string() });
        }
        Err(format!("{} sent Browser round too many redirects", request.url))
    })
}

/// A script's text, from its address (fetched without cookies, as
/// pictures are).
fn fetch_script(address: &str) -> Option<String> {
    fetch_text(address, script::MAX_SCRIPT_SIZE)
}

/// Text from an address (fetched without cookies, as pictures are), if it
/// comes and is no longer than `limit`.
fn fetch_text(address: &str, limit: usize) -> Option<String> {
    let mut target = Url::parse(address)?;
    for _ in 0..4 {
        let raw = genesis::net::fetch(&target.to_string()).ok()?;
        let response = Response::parse(&raw)?;
        match response.redirect().and_then(|location| target.join(location)) {
            Some(next) => target = next,
            None if response.status == 200 && response.body.len() <= limit => return Some(response.text()),
            None => return None,
        }
    }
    None
}

/// The style sheets a page links to (and those they `@import`), fetched
/// and read, by their `<link>` element.
fn fetch_style_sheets(tree: &dom::Tree, page: &Url, env: &Env) -> Vec<(dom::NodeId, Sheet)> {
    let mut sheets = Vec::new();
    let mut fetched = 0;
    for (node, href) in css::links(tree, env) {
        let Some(address) = page.join(&href) else { continue };
        if fetched >= MAX_SHEETS {
            break;
        }
        fetched += 1;
        let Some(text) = fetch_text(&address.to_string(), MAX_SHEET_SIZE) else { continue };
        let sheet = css::parse(&text);
        // What it brings in comes before its own rules.
        for (import, media) in &sheet.imports {
            if fetched < MAX_SHEETS
                && css::media_matches(media, env)
                && let Some(target) = address.join(import)
            {
                fetched += 1;
                if let Some(text) = fetch_text(&target.to_string(), MAX_SHEET_SIZE) {
                    sheets.push((node, css::parse(&text)));
                }
            }
        }
        sheets.push((node, sheet));
    }
    sheets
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

/// What to call a download: the name the server gives it, or the last part
/// of its address; with only letters, digits and a little punctuation.
fn file_name(url: &Url, disposition: Option<&str>) -> String {
    let given = disposition.and_then(|text| {
        let lower = text.to_ascii_lowercase();
        let (at, extended) = match lower.find("filename*=") {
            Some(at) => (at + 10, true),
            None => (lower.find("filename=")? + 9, false),
        };
        let value = text[at..].split(';').next()?.trim().trim_matches('"');
        // filename*=UTF-8''name%20here
        let value = if extended { value.rsplit("''").next()? } else { value };
        Some(url::decode_query(value))
    });
    let path = url.path.split('?').next().unwrap_or("");
    let last = url::decode_query(path.rsplit('/').next().unwrap_or(""));
    let raw = given.filter(|name| !name.trim().is_empty()).unwrap_or(last);
    let clean: String = raw.chars().map(|c| if c.is_alphanumeric() || " ._-()".contains(c) { c } else { '_' }).collect();
    let clean: String = clean.trim_matches(['.', ' ']).chars().take(80).collect();
    if clean.is_empty() { String::from("download") } else { clean }
}

/// Saves `body` in the Downloads folder as `name` (or "name (2)" and so
/// on, if that's taken). Returns where.
fn save_download(name: &str, body: &[u8]) -> Result<String, String> {
    let _ = genesis::make_dir(DOWNLOADS);
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    let path = (1..100)
        .map(|n| if n == 1 { format!("{DOWNLOADS}/{name}") } else { format!("{DOWNLOADS}/{stem} ({n}){extension}") })
        .find(|path| genesis::File::open(path).is_err())
        .ok_or_else(|| String::from("there are too many files of that name"))?;
    let mut file = genesis::File::create(&path).map_err(|e| e.message().to_string())?;
    file.write_bytes(body).map_err(|e| e.message().to_string())?;
    file.close().map_err(|e| e.message().to_string())?;
    Ok(path)
}

fn size_text(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        n if n < 1 << 20 => format!("{} KB", n.div_ceil(1024)),
        n => format!("{:.1} MB", n as f32 / (1 << 20) as f32),
    }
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

impl Tab {
    fn new(target: Option<Url>, from: Option<Url>) -> Tab {
        Tab {
            url: None,
            document: Document::default(),
            page: Page::default(),
            laid_out: 0,
            scroll: 0,
            aim: 0,
            back: Vec::new(),
            forward: Vec::new(),
            pending: Some(Request { url: target, form: None, from }),
            status: String::new(),
            hovered: None,
            pictures: Vec::new(),
            queue: VecDeque::new(),
            queued: 0,
            scaled: Vec::new(),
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
        }
    }

    /// What the strip calls it.
    fn name(&self) -> String {
        if let Some(request) = &self.pending {
            // (A tab opened behind this one loads once it's shown.)
            return match &request.url {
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

    /// Goes to `target`, remembering where we were for Back.
    fn go(&mut self, target: Option<Url>, form: Option<String>, from: Option<Url>) {
        self.back.push(self.url.clone());
        self.forward.clear();
        self.pending = Some(Request { url: target, form, from });
    }

    fn go_back(&mut self) {
        if let Some(previous) = self.back.pop() {
            self.forward.push(self.url.clone());
            self.pending = Some(Request { url: previous, form: None, from: None });
        }
    }

    fn go_forward(&mut self) {
        if let Some(next) = self.forward.pop() {
            self.back.push(self.url.clone());
            self.pending = Some(Request { url: next, form: None, from: None });
        }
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

    /// Fetches and shows a page from the web (sending `answers`, a form's,
    /// if there are some), following redirects, with the site's cookies
    /// (`from` is the page that asked for it). Waits until it's done; the
    /// window says it's loading meanwhile. Returns whether a page came
    /// (rather than an error, or a download).
    fn load(&mut self, mut url: Url, mut answers: Option<String>, from: Option<Url>, saved: &mut Saved) -> bool {
        // Asked for by another site's page? (Browser's own pages count as
        // the user's.)
        let cross_site = from.is_some_and(|from| from.scheme != INTERNAL && cookies::site(from.host()) != cookies::site(url.host()));
        for _ in 0..8 {
            let mut page_scripts = None;
            let mut page_sheets = Vec::new();
            let (mut page_tree, mut page_styles) = (None, None);
            url = url::unwrap_redirect(url);
            let address = url.to_string();
            // (Only the first request sends the form; a redirect after it
            // is followed by just asking.)
            let context = Context { cross_site, post: answers.is_some() };
            let cookie = saved.cookie_header(&url, context);
            let fetched = genesis::net::request(&address, answers.take().as_deref(), cookie.as_deref());
            let raw = match fetched {
                Ok(raw) => raw,
                Err(problem) => {
                    let lines = [format!("Browser couldn't get {address}: {problem}."), String::from("Check the network with 'net' in the terminal, or try again.")];
                    self.show(Some(url), message("Couldn't open this page", &lines), String::from("Couldn't open the page"));
                    return false;
                }
            };
            let Some(response) = Response::parse(&raw) else {
                self.show(Some(url), message("That isn't a web page", &[format!("{address} didn't answer like a web server.")]), String::new());
                return false;
            };
            saved.take_cookies(&url, &response);
            if let Some(location) = response.redirect()
                && let Some(next) = url.join(location)
            {
                url = next;
                continue;
            }
            let kind = response.content_type();
            let mut page = response.status < 400;
            let document = if kind.contains("html") || kind.contains("xml") {
                let text = response.text();
                // Sites that are only scripts and data are read from the
                // data (YouTube); other pages as their HTML, once their
                // scripts have run.
                let document = match youtube::read(&url, &text) {
                    Some(document) => document,
                    None => {
                        let tree = dom::parse(&text);
                        page_sheets = fetch_style_sheets(&tree, &url, &self.env);
                        if Scripts::wanted(&tree) && response.status < 400 {
                            let mut scripts = start_scripts(tree, &url, &saved.jar);
                            // A page whose script sends the reader on.
                            if let Some(next) = scripts.take_navigation().and_then(|target| Url::parse(&target)) {
                                url = next;
                                continue;
                            }
                            let (document, styles) = render(&scripts.page.borrow().tree, &page_sheets, &self.env, self.reader);
                            page_styles = styles;
                            page_scripts = Some(scripts);
                            document
                        } else {
                            let (document, styles) = render(&tree, &page_sheets, &self.env, self.reader);
                            page_styles = styles;
                            page_tree = Some(tree);
                            document
                        }
                    }
                };
                if document.blocks.is_empty() && document.refresh.is_none() { made_by_scripts(&url, document) } else { document }
            } else if kind.starts_with("text/") || kind.contains("json") || kind.contains("javascript") {
                let run = Run { text: response.text(), code: true, ..Run::default() };
                Document { blocks: vec![Block { kind: Kind::Preformatted, runs: vec![run], ..Block::default() }], ..Document::default() }
            } else if kind.starts_with("image/") && response.status < 400 {
                // A picture on its own: shown as a page of just it.
                let name = file_name(&url, None);
                html::parse(&format!("<title>{}</title><p><img src=\"{}\"></p>", escape(&name), escape(&address)))
            } else if response.status < 400 {
                // Anything else is a file to keep: if it all came. (The
                // network keeps only so much of an answer.)
                page = false;
                let name = file_name(&url, response.header("content-disposition"));
                let expected = response.header("content-length").and_then(|length| length.trim().parse::<usize>().ok());
                let cut_short = match expected {
                    Some(length) => response.body.len() < length,
                    None => raw.len() >= MAX_DOWNLOAD,
                };
                let saved = if cut_short {
                    Err(format!("it's bigger than Browser can download ({} MB), or the connection ended before it all came", MAX_DOWNLOAD >> 20))
                } else {
                    save_download(&name, &response.body)
                };
                match saved {
                    Ok(path) => {
                        let mut document = message(&format!("Downloaded {name}"), &[
                            format!("Saved {} to {path}.", size_text(response.body.len())),
                            String::from("Open it from Files, in the Downloads folder."),
                        ]);
                        document.title = format!("Downloaded {name}");
                        document
                    }
                    Err(problem) => message("Couldn't save the download", &[format!("Browser couldn't save {name} in {DOWNLOADS}: {problem}.")]),
                }
            } else {
                message("Browser can't show this", &[format!("{address} is a file of type {kind}, and the server said {}.", response.status)])
            };
            // Pages that only send the reader on elsewhere.
            if let Some(refresh) = &document.refresh
                && document.blocks.len() < 4
                && let Some(next) = url.join(refresh)
            {
                url = next;
                continue;
            }
            let size = size_text(raw.len());
            let note = if response.status >= 400 { format!("The server said {} · {size}", response.status) } else { format!("Done · {size}") };
            self.show(Some(url), document, note);
            self.sheets = page_sheets;
            self.tree = page_tree;
            self.styles = page_styles;
            if let Some(scripts) = page_scripts {
                self.attach_scripts(scripts, saved.jar.clone());
            }
            return page;
        }
        self.show(Some(url), message("Too many redirects", &[String::from("The site kept sending Browser elsewhere.")]), String::new());
        false
    }

    fn show(&mut self, url: Option<Url>, document: Document, status: String) {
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
        let count = self.document.images.len();
        self.pictures = (0..count).map(|i| if i < MAX_PICTURES { Slot::Waiting } else { Slot::Failed }).collect();
        self.queue = (0..count.min(MAX_PICTURES)).collect();
        self.queued = self.queue.len();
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

    /// Shows the page again as its scripts left it. Pictures already
    /// fetched stay, and so do boxes whose words the scripts didn't change.
    fn replace_document(&mut self, document: Document) {
        let old_sources: Vec<String> = self.document.images.iter().map(|p| p.source.clone()).collect();
        let mut old_pictures: Vec<Option<Slot>> = core::mem::take(&mut self.pictures).into_iter().map(Some).collect();
        let mut old_scaled = core::mem::take(&mut self.scaled);
        let mut old_boxes: Vec<(Option<usize>, Option<TextField>)> = self.document.fields.iter().map(|f| f.node).zip(core::mem::take(&mut self.boxes)).collect();
        self.queue.clear();
        for (i, picture) in document.images.iter().enumerate() {
            let kept = (0..old_sources.len()).find(|&j| old_sources[j] == picture.source && old_pictures[j].is_some());
            match kept {
                Some(j) => {
                    let slot = old_pictures[j].take().unwrap_or(Slot::Failed);
                    if matches!(slot, Slot::Waiting) {
                        self.queue.push_back(i);
                    }
                    self.pictures.push(slot);
                    self.scaled.push(old_scaled.get_mut(j).and_then(Option::take));
                }
                None if i < MAX_PICTURES => {
                    self.pictures.push(Slot::Waiting);
                    self.queue.push_back(i);
                    self.scaled.push(None);
                }
                None => {
                    self.pictures.push(Slot::Failed);
                    self.scaled.push(None);
                }
            }
        }
        self.queued = self.pictures.iter().filter(|slot| !matches!(slot, Slot::Failed)).count().max(self.queue.len());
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

    /// Fetches the next picture on the page, and lays the page out again
    /// with it.
    fn load_next_picture(&mut self) {
        let Some(index) = self.queue.pop_front() else { return };
        let source = self.document.images[index].source.clone();
        self.pictures[index] = match self.fetch_picture(&source) {
            Ok(image) if image.width * image.height > 1 => {
                // Big ones are kept no wider than they'll ever be shown.
                let image = if image.width > MAX_PICTURE_WIDTH {
                    let height = (image.height * MAX_PICTURE_WIDTH / image.width).max(1);
                    image.resized(MAX_PICTURE_WIDTH, height)
                } else {
                    image
                };
                Slot::Loaded(image)
            }
            _ => Slot::Failed,
        };
        self.laid_out = 0;
    }

    /// A picture, from the address the page gives it (or held in a data:
    /// address).
    fn fetch_picture(&self, source: &str) -> Result<Image, &'static str> {
        let bytes = match url::data(source) {
            Some(bytes) => bytes,
            None => {
                let mut target = self.base().and_then(|base| base.join(source)).or_else(|| Url::parse(source)).ok_or("not an address")?;
                let mut body = None;
                for _ in 0..4 {
                    let raw = genesis::net::fetch(&target.to_string()).map_err(|_| "couldn't fetch it")?;
                    let response = Response::parse(&raw).ok_or("not a web server's answer")?;
                    match response.redirect().and_then(|location| target.join(location)) {
                        Some(next) => target = next,
                        None if response.status == 200 => {
                            body = Some(response.body);
                            break;
                        }
                        None => return Err("the server didn't send it"),
                    }
                }
                body.ok_or("too many redirects")?
            }
        };
        genesis_image::decode(&bytes)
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

    fn page_rect(&self) -> Rect {
        Rect::new(0, TOP, self.ui.width(), self.ui.height() - TOP - STATUS_BAR)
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

    /// Opens a tab, shown at once, for `target` (a new tab's page if none).
    fn open_tab(&mut self, target: Option<Url>) {
        if self.tabs.len() >= MAX_TABS {
            self.tab().status = format!("That's the most tabs Browser keeps open ({MAX_TABS}): close one first");
            return;
        }
        self.tabs.insert((self.current + 1).min(self.tabs.len()), Tab::new(target, None));
        self.current = if self.tabs.len() == 1 { 0 } else { self.current + 1 };
        self.address.set_text("");
    }

    /// Closes tab `index`; the last one closing leaves a new tab.
    fn close_tab(&mut self, index: usize) {
        if self.tabs.len() == 1 {
            self.tabs[0] = Tab::new(None, None);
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
        let text = self.tab().url.as_ref().map(ToString::to_string).unwrap_or_default();
        self.address.set_text(&text);
        self.ui.focus(PAGE);
    }

    /// Loads the current tab's page; the address bar follows it, and a
    /// new tab's search box gets the keyboard. Pages from the web go in the
    /// history.
    fn load(&mut self, request: Request) {
        let new_tab = request.url.is_none();
        match request.url {
            None => {
                let document = html::parse(&self.new_tab_page());
                self.tab().show(None, document, String::new());
            }
            Some(url) if url.scheme == INTERNAL => {
                let (url, html) = self.internal_page(&url);
                self.tab().show(Some(url), html::parse(&html), String::new());
            }
            Some(url) => {
                let tab = &mut self.tabs[self.current];
                if tab.load(url, request.form, request.from, &mut self.saved) {
                    let tab = &self.tabs[self.current];
                    if let Some(url) = &tab.url {
                        let (address, title) = (url.to_string(), tab.name());
                        self.saved.visited(&address, &title);
                    }
                }
            }
        }
        self.typing = false;
        let text = self.tab().url.as_ref().map(ToString::to_string).unwrap_or_default();
        self.address.set_text(&text);
        let first = self.tab().first_box().filter(|_| new_tab);
        self.ui.focus(first.map_or(PAGE, |field| FIELD + field as u32));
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
                    html.push_str("<p>The pages you've visited, newest first. Browser keeps them in /data/Browser on your GENESIS drive (encrypted, if your files are). <a href=\"genesis://history/clear\">Clear the history</a>, or see the <a href=\"genesis://cookies\">cookies</a> sites have left.</p>");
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
                let html = format!("<title>Not found</title><h1>No such page</h1><p>Browser has no page called genesis://{}. It has genesis://history, genesis://bookmarks and genesis://cookies.</p>", escape(name));
                (url.clone(), html)
            }
        }
    }

    /// Opens `target` in a new tab behind this one; it loads once it's
    /// shown.
    fn open_behind(&mut self, target: Url) {
        if self.tabs.len() >= MAX_TABS {
            self.tab().status = format!("That's the most tabs Browser keeps open ({MAX_TABS}): close one first");
            return;
        }
        let host = if target.scheme == INTERNAL { target.to_string() } else { target.host().to_string() };
        let from = self.tabs[self.current].url.clone();
        self.tabs.insert(self.current + 1, Tab::new(Some(target), from));
        self.tab().status = format!("Opened {host} in a new tab (Ctrl+Tab goes to it)");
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
            Event::Scroll(rows) => self.scroll_by(rows * 48),
            Event::MouseMove { x, y } => {
                self.mouse = (x, y);
                let tab = &mut self.tabs[self.current];
                tab.hovered = if on_page(x, y) { layout::link_at(&tab.page, x, y - page.y + tab.scroll) } else { None };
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
                let tab = &mut self.tabs[self.current];
                let (x, y) = (x, y - page.y + tab.scroll);
                let link = layout::link_at(&tab.page, x, y).map(|link| tab.document.links[link].clone());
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
            let url = self.tab().url.clone();
            self.tab().pending = Some(Request { url, form: None, from: None });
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
        if self.ui.shortcut(b'j') {
            let tab = &self.tabs[self.current];
            let lines = tab.scripts.as_ref().map(|scripts| scripts.page.borrow().console.clone());
            self.console = (tab.name(), lines);
            self.open_tab(Some(internal("console", "")));
        }
        // Esc: away with the suggestions, or the find bar.
        if self.ui.take_key(keys::ESCAPE) {
            if self.typing && self.ui.focused() == Some(ADDRESS) {
                self.typing = false;
            } else if self.find.open {
                self.close_find();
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
        let loading = self.tabs[current].pending.is_some();

        // The page, laid out for the window's width.
        let tab = &mut self.tabs[current];
        if tab.laid_out != width {
            let started = genesis::cycles();
            let pictures = &tab.pictures;
            let shown = |i: usize| match pictures.get(i) {
                Some(Slot::Loaded(image)) => Shown::Loaded(image.width, image.height),
                Some(Slot::Waiting) => Shown::Waiting,
                _ => Shown::Failed,
            };
            // As boxes, in the page's own layout; or as a reader view.
            let boxed = tab.styles.as_ref().and_then(|styles| {
                let laid = |tree: &dom::Tree| boxes::layout(tree, styles, &tab.document, width - SCROLLBAR, &shown);
                match (&tab.scripts, &tab.tree) {
                    (Some(scripts), _) => Some(laid(&scripts.page.borrow().tree)),
                    (None, Some(tree)) => Some(laid(tree)),
                    (None, None) => None,
                }
            });
            tab.page = boxed.unwrap_or_else(|| layout::layout(&tab.document, width - SCROLLBAR, &shown));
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
        }
        if self.find.open {
            self.update_matches();
        }
        let tab = &mut self.tabs[current];
        let max_scroll = tab.max_scroll(page.h);
        // A page with style sheets is drawn in its own colours (white and
        // black unless it says), as other browsers draw it; others in
        // Genesis's.
        let styled = tab.document.styled;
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
        for decoration in &tab.page.decorations {
            match *decoration {
                Decoration::Rule { x, y, width } => window.fill_rect(x, top + y, width, 1, line),
                Decoration::Bar { x, y, height } => window.fill_rect(x, top + y, 3, height, if styled { line } else { p.stroke_strong }),
                Decoration::Panel { x, y, width, height } => window.fill_round_rect(x, top + y, width, height, 6, panel),
                Decoration::Fill { x, y, width, height, color, radius } => {
                    if styled {
                        if radius > 0 {
                            window.fill_round_rect(x, top + y, width, height, radius, rgb(color));
                        } else {
                            window.fill_rect(x, top + y, width, height, rgb(color));
                        }
                    }
                }
            }
        }
        for placed in &tab.page.images {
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
        // What the find bar found: all of it, and the one gone to brighter.
        if self.find.open {
            for (n, &(index, start, end)) in self.find.matches.iter().enumerate() {
                let piece = &tab.page.pieces[index];
                let y = top + piece.y;
                if y + piece.height < page.y || y > page.bottom() {
                    continue;
                }
                let face = piece.font.face();
                let x = piece.x + face.width(&piece.text[..start]) as i32;
                let w = face.width(&piece.text[start..end]) as i32;
                let (color, amount) = if n == self.find.current { (Color(255, 150, 0), 200) } else { (Color(255, 214, 10), 120) };
                window.blend_rect(x - 1, y, w + 2, piece.height - 2, color, amount);
            }
        }
        for piece in &tab.page.pieces {
            let y = top + piece.y;
            if y + piece.height < page.y || y > page.bottom() {
                continue;
            }
            let face = piece.font.face();
            // The page's own colour for it, on a page drawn in its colours.
            let own = piece.color.filter(|_| styled).map(rgb);
            let color = match piece.role {
                Role::Text => own.unwrap_or(page_text),
                Role::Faint => own.unwrap_or(faint),
                Role::Code => {
                    window.fill_rect(piece.x - 2, y, piece.width + 4, piece.height - 2, panel);
                    own.unwrap_or(page_text)
                }
                Role::Link(link) => {
                    let color = own.unwrap_or(link_color);
                    if tab.hovered == Some(link) {
                        window.fill_rect(piece.x, y + face.ascent as i32 + 3, piece.width, 1, color);
                    }
                    color
                }
            };
            window.draw_text_in(piece.x, y, &piece.text, face, color);
            if styled && piece.underline {
                window.fill_rect(piece.x, y + face.ascent as i32 + 3, piece.width, 1, color);
            }
            if styled && piece.strike {
                window.fill_rect(piece.x, y + face.ascent as i32 * 2 / 3, piece.width, 1, color);
            }
        }

        // The page's forms: its boxes and buttons work wherever they're
        // wholly in view (partly hidden ones are just drawn).
        let mut send = None;
        let mut pressed = None;
        for placed in tab.page.fields.clone() {
            let y = top + placed.y;
            if y + placed.height < page.y || y > page.bottom() {
                continue;
            }
            let rect = Rect::new(placed.x, y, placed.width, placed.height);
            let whole = y >= page.y && y + placed.height <= page.bottom() && !loading && !covered.iter().any(|&over| overlaps(over, rect));
            let field = &tab.document.fields[placed.field];
            let (id, form) = (FIELD + placed.field as u32, field.form);
            if matches!(field.control, Control::Submit | Control::Button) {
                let label = layout::button_label(field).to_string();
                if whole {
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
            } else if let Some(Some(text)) = tab.boxes.get_mut(placed.field) {
                if whole {
                    if self.ui.text_field(id, rect, text).submitted {
                        send = Some((form, None));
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
        let loading = tab.pending.is_some();
        if loading {
            window.blend_rect(page.x, page.y, page.w, page.h, p.card, 140);
            let text = "Loading…";
            let x = page.x + (page.w - fonts::SUBTITLE.width(text) as i32) / 2;
            window.draw_text_in(x, page.y + page.h / 2 - 20, text, &fonts::SUBTITLE, p.text_secondary);
        }
        if self.find.open {
            self.find_bar(page);
        }

        self.draw_tabs();

        // The toolbar.
        let window = self.ui.window();
        window.fill_rect(0, TOP - 1, width, 1, p.stroke);
        let tab = &self.tabs[current];
        let (can_go_back, can_go_forward) = (!tab.back.is_empty(), !tab.forward.is_empty());
        let y = TABS + 8;
        if self.ui.button(BACK, Rect::new(12, y, 40, 36), "←", Style::Quiet) && can_go_back {
            self.tab().go_back();
        }
        if self.ui.button(FORWARD, Rect::new(56, y, 40, 36), "→", Style::Quiet) && can_go_forward {
            self.tab().go_forward();
        }
        if self.ui.button(RELOAD, Rect::new(100, y, 74, 36), "Reload", Style::Quiet) {
            let url = self.tab().url.clone();
            self.tab().pending = Some(Request { url, form: None, from: None });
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

        // The status bar: where a link goes, or how loading went.
        let tab = &self.tabs[current];
        let bar = height - STATUS_BAR;
        let status = match tab.hovered {
            Some(link) => {
                let href = &tab.document.links[link];
                tab.base().and_then(|b| b.join(href)).map_or_else(|| href.clone(), |u| u.to_string())
            }
            None if loading => String::from("Loading…"),
            None if !tab.queue.is_empty() => format!("{} · Pictures: {} of {}", tab.status, tab.queued - tab.queue.len(), tab.queued),
            None => tab.status.clone(),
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
        let started = genesis::cycles();
        self.ui.present();
        self.timing.present += genesis::cycles() - started;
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

    /// The strip of tabs, and the toolbar's background joined to the one
    /// shown.
    fn draw_tabs(&mut self) {
        let p = self.ui.palette();
        let width = self.ui.width();
        let names: Vec<String> = self.tabs.iter().map(Tab::name).collect();
        let (current, mouse) = (self.current, self.mouse);
        let window = self.ui.window();
        window.fill_rect(0, 0, width, TABS, p.layer);
        let plus = 34;
        let tab_w = ((width - 16 - plus - 8) / names.len().max(1) as i32).clamp(56, 240);
        let mut rects = Vec::new();
        let mut x = 8;
        for (i, name) in names.iter().enumerate() {
            if x + tab_w > width - plus - 8 {
                break;
            }
            let rect = Rect::new(x, 6, tab_w - 4, TABS - 6);
            let close = Rect::new(rect.right() - 28, rect.y + (rect.h - 22) / 2, 22, 22);
            if i == current {
                // Joined to the toolbar below it.
                window.fill_round_rect(rect.x, rect.y, rect.w, rect.h + 12, 8, p.chrome);
            } else if rect.contains(mouse) {
                window.fill_round_rect(rect.x, rect.y + 2, rect.w, rect.h - 6, 8, p.card);
            }
            let text_w = (close.x - rect.x - 18).max(8) as usize;
            let name = genesis::gui::ellipsize(&fonts::UI, name, text_w);
            let color = if i == current { p.text } else { p.text_secondary };
            window.draw_text_in(rect.x + 14, fonts::UI.centered_top(rect.y, rect.h), &name, &fonts::UI, color);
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
