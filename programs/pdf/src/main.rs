//! PDF: shows a PDF document's pages, one under another, drawn by
//! genesis-pdf at the window's width. `pdf file.pdf`, or open one from
//! Files (or drop one on the window). The mouse wheel, the arrow keys,
//! Page Up and Page Down, Home and End scroll; + and - zoom (0 fits the
//! width again).
//!
//! Only the pages in view (and those next to them) are drawn and kept,
//! between events: the ones in view first, then those next to them, each
//! on a core of its own (a page alone gets every core for its pictures).
//! Each thread drawing has a document of its own, all reading one copy of
//! the file.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use genesis::gui::{fonts, keys};
use genesis::sync::Mutex;
use genesis::ui::{Rect, Style, Ui};
use genesis::{Color, Event, Window};
use genesis_pdf::{Document, Fallbacks};
use genesis_text::Font;

genesis::entry!(main);

const TOOLBAR: i32 = 52;
const GAP: i32 = 16;
const FONTS: &str = "/boot/genesis/fonts";
const ZOOM_OUT: u32 = 1;
const FIT: u32 = 2;
const ZOOM_IN: u32 = 3;
const ZOOMS: [f32; 7] = [0.5, 0.67, 0.8, 1.0, 1.25, 1.5, 2.0];

struct Viewer {
    ui: Ui,
    doc: Option<Document>,
    name: String,
    problem: Option<String>,
    fallbacks: Fallbacks,
    /// Which of ZOOMS (fitting the width is 3).
    zoom: usize,
    /// How far down the pages are scrolled, in pixels.
    scroll: i32,
    /// Each page drawn: the width it was drawn at, its pixels and height.
    pages: Vec<Option<(usize, Vec<u32>, usize)>>,
    title: String,
    /// The fallback fonts' files (sans, italic, mono), read once.
    font_files: [Option<&'static [u8]>; 3],
    /// What the threads drawing pages at once use, one each.
    drawers: Vec<Mutex<Option<Drawer>>>,
}

/// A document and fonts of a thread's own, for drawing pages at the same
/// time as others.
struct Drawer {
    doc: Document,
    fallbacks: Fallbacks,
}

// SAFETY: a drawer is only used by one thread at a time (behind its
// mutex), and what's inside it (its documents' `Rc`s) isn't shared with
// anything outside it: drawing hands back only pixels.
unsafe impl Send for Drawer {}

/// Fallback fonts made from files already read (cheap: nothing is copied).
fn fallbacks_from(files: &[Option<&'static [u8]>; 3]) -> Fallbacks {
    let font = |i: usize| files[i].and_then(|data| Font::from_static(data, 0).ok()).map(Rc::new);
    Fallbacks { sans: font(0), italic: font(1), mono: font(2) }
}

/// Threads drawing pages at once: up to 4 (each keeps its own caches).
fn drawer_count() -> usize {
    genesis::thread::pool().threads().min(4)
}

fn main() {
    let window = match Window::new("PDF", 900, 760) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("pdf: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.set_resizable(420, 320);
    window.take_files();
    // Read once, for as long as the program runs, and shared by every
    // thread's fonts.
    let read = |name: &str| genesis::read_file(&format!("{FONTS}/{name}")).ok().map(|d| &*Box::leak(d.into_boxed_slice()));
    let font_files = [read("NotoSans.ttf"), read("NotoSans-Italic.ttf"), read("NotoSansMono.ttf")];
    let fallbacks = fallbacks_from(&font_files);
    let mut viewer = Viewer {
        ui: Ui::new(window),
        doc: None,
        name: String::new(),
        problem: None,
        fallbacks,
        zoom: 3,
        scroll: 0,
        pages: Vec::new(),
        title: String::new(),
        font_files,
        drawers: Vec::new(),
    };
    let path = genesis::args().trim().to_string();
    if path.is_empty() {
        viewer.problem = Some(String::from("Open a PDF from Files, or drop one here."));
    } else {
        viewer.open(&path);
    }
    loop {
        viewer.draw();
        // Pages still to draw: one now, then look for events again.
        let event = if viewer.draw_some() { viewer.ui.poll_event() } else { Some(viewer.ui.next_event()) };
        match event {
            Some(Event::Close) => break,
            Some(event) => viewer.handle(event),
            None => {}
        }
    }
}

impl Viewer {
    fn open(&mut self, path: &str) {
        self.name = path.rsplit('/').next().unwrap_or(path).to_string();
        let opened = genesis::read_file(path).map_err(|p| format!("Can't open {}: {p}.", self.name)).and_then(|data| Document::open(data).map_err(|p| format!("Can't show {}: {p}.", self.name)));
        match opened {
            Ok(doc) => {
                self.pages = (0..doc.pages.len()).map(|_| None).collect();
                // Each drawer opens it again when first wanted.
                self.drawers = (0..drawer_count()).map(|_| Mutex::new(None)).collect();
                if let Some(title) = doc.title() {
                    genesis::println!("pdf: {} ({title}), {} pages", self.name, doc.pages.len());
                }
                (self.doc, self.problem, self.scroll) = (Some(doc), None, 0);
            }
            Err(problem) => (self.doc, self.problem) = (None, Some(problem)),
        }
    }

    /// How wide pages are drawn.
    fn page_width(&self) -> i32 {
        ((self.ui.width() - 2 * GAP) as f32 * ZOOMS[self.zoom]).max(100.0) as i32
    }

    /// Where each page is: its top (in the scrolled column) and height.
    fn layout(&self) -> Vec<(i32, i32)> {
        let Some(doc) = &self.doc else { return Vec::new() };
        let width = self.page_width() as f32;
        let mut top = GAP;
        doc.pages
            .iter()
            .map(|p| {
                let (w, h) = p.size();
                let height = (width * h / w.max(1.0)) as i32;
                let place = (top, height);
                top += height + GAP;
                place
            })
            .collect()
    }

    fn total_height(&self) -> i32 {
        self.layout().last().map_or(0, |&(top, h)| top + h + GAP)
    }

    fn view_height(&self) -> i32 {
        self.ui.height() - TOOLBAR
    }

    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.clamp(0, (self.total_height() - self.view_height()).max(0));
    }

    /// The page at the middle of the view (from 0).
    fn current_page(&self) -> usize {
        let middle = self.scroll + self.view_height() / 2;
        self.layout().iter().position(|&(top, h)| middle < top + h + GAP).unwrap_or(0)
    }

    /// Draws pages that are in view (or next to it) but not drawn at this
    /// width yet: those in view first, as many at once as there are
    /// drawers. Returns whether there were any.
    fn draw_some(&mut self) -> bool {
        let Some(doc) = &self.doc else { return false };
        let width = self.page_width() as usize;
        let layout = self.layout();
        // From a screenful above to three below, so the next pages are
        // drawn (together) before they're wanted.
        let (from, to) = (self.scroll - self.view_height(), self.scroll + 4 * self.view_height());
        let wanted: Vec<usize> = layout.iter().enumerate().filter(|&(_, &(top, h))| top + h > from && top < to).map(|(i, _)| i).collect();
        // Forget pages far away.
        for (i, page) in self.pages.iter_mut().enumerate() {
            if page.is_some() && !wanted.contains(&i) {
                *page = None;
            }
        }
        // The pages in view first; once they're there, those near them.
        let visible = |i: &usize| layout[*i].0 + layout[*i].1 > self.scroll && layout[*i].0 < self.scroll + self.view_height();
        let missing = |i: &usize| self.pages[*i].as_ref().is_none_or(|p| p.0 != width);
        let in_view: Vec<usize> = wanted.iter().copied().filter(visible).filter(missing).collect();
        let batch: Vec<usize> = if in_view.is_empty() { wanted.iter().copied().filter(missing).collect() } else { in_view };
        if batch.is_empty() {
            return false;
        }
        let count = batch.len().min(self.drawers.len());
        if count <= 1 {
            // One page: on this thread, with every core for its pictures.
            let i = batch[0];
            let (pixels, height) = genesis_pdf::render_with(doc, i, width, &self.fallbacks, &genesis::thread::parallel);
            self.pages[i] = Some((width, pixels, height));
            return true;
        }
        let pages = &batch[..count];
        let drawn: Vec<Mutex<Option<(Vec<u32>, usize)>>> = (0..count).map(|_| Mutex::new(None)).collect();
        let (drawers, bytes, files) = (&self.drawers, doc.bytes(), &self.font_files);
        genesis::thread::parallel(count, &|j| {
            let mut drawer = drawers[j].lock();
            if drawer.is_none()
                && let Ok(doc) = Document::open_shared(bytes.clone())
            {
                *drawer = Some(Drawer { doc, fallbacks: fallbacks_from(files) });
            }
            if let Some(d) = drawer.as_ref() {
                *drawn[j].lock() = Some(genesis_pdf::render(&d.doc, pages[j], width, &d.fallbacks));
            }
        });
        for (j, page) in drawn.into_iter().enumerate() {
            if let Some((pixels, height)) = page.into_inner() {
                self.pages[pages[j]] = Some((width, pixels, height));
            }
        }
        true
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Scroll(rows) => self.scroll += rows * 48,
            Event::Resize { .. } => {}
            Event::Drop { .. } => {
                if let Some(path) = self.ui.window().dropped() {
                    self.open(&path);
                }
            }
            _ => {}
        }
        if let Some(key) = self.ui.key() {
            let page = self.view_height() - 40;
            match key.code {
                keys::DOWN => self.scroll += 48,
                keys::UP => self.scroll -= 48,
                keys::PAGE_DOWN | b' ' => self.scroll += page,
                keys::PAGE_UP => self.scroll -= page,
                keys::HOME => self.scroll = 0,
                keys::END => self.scroll = i32::MAX / 2,
                b'+' | b'=' => self.set_zoom(self.zoom + 1),
                b'-' => self.set_zoom(self.zoom.saturating_sub(1)),
                b'0' => self.set_zoom(3),
                _ => {}
            }
        }
        self.clamp_scroll();
    }

    /// Zooms, keeping the same place of the same page in view.
    fn set_zoom(&mut self, zoom: usize) {
        let zoom = zoom.min(ZOOMS.len() - 1);
        if zoom == self.zoom {
            return;
        }
        let before = self.total_height().max(1);
        let fraction = self.scroll as f32 / before as f32;
        self.zoom = zoom;
        self.scroll = (fraction * self.total_height() as f32) as i32;
        self.clamp_scroll();
    }

    fn draw(&mut self) {
        let p = self.ui.palette();
        let (width, height) = (self.ui.width(), self.ui.height());
        // The pages, on a grey desk.
        let desk = p.layer.mix(Color::BLACK, 40);
        self.ui.clear(desk);
        let layout = self.layout();
        let page_width = self.page_width();
        let left = ((width - page_width) / 2).max(GAP);
        for (i, &(top, h)) in layout.iter().enumerate() {
            let y = TOOLBAR + top - self.scroll;
            if y + h < TOOLBAR || y > height {
                continue;
            }
            let window = self.ui.window();
            match &self.pages[i] {
                Some((w, pixels, ph)) if *w as i32 == page_width => blit(window, pixels, *w, *ph, left, y, TOOLBAR),
                _ => {
                    window.fill_rect(left, y.max(TOOLBAR), page_width, (y + h).min(height) - y.max(TOOLBAR), Color::WHITE);
                }
            }
        }
        if let Some(problem) = self.problem.clone() {
            self.ui.text(24, TOOLBAR + 24, &problem, &fonts::UI, p.text);
        }
        // The toolbar.
        self.ui.window().fill_rect(0, 0, width, TOOLBAR, p.chrome);
        self.ui.window().fill_rect(0, TOOLBAR - 1, width, 1, p.stroke);
        let count = self.doc.as_ref().map_or(0, |d| d.pages.len());
        let status = if count > 0 { format!("{}   Page {} of {}", self.name, self.current_page() + 1, count) } else { self.name.clone() };
        self.ui.text_any(16, 17, &status, &fonts::UI, p.text);
        let zoom_text = format!("{}%", (ZOOMS[self.zoom] * 100.0) as i32);
        let bx = width - 16 - 3 * 44 - 70;
        if self.ui.button(ZOOM_OUT, Rect::new(bx, 8, 40, 36), "-", Style::Normal) {
            self.set_zoom(self.zoom.saturating_sub(1));
        }
        self.ui.text(bx + 50, 17, &zoom_text, &fonts::UI, p.text_secondary);
        if self.ui.button(ZOOM_IN, Rect::new(bx + 104, 8, 40, 36), "+", Style::Normal) {
            self.set_zoom(self.zoom + 1);
        }
        if self.ui.button(FIT, Rect::new(bx + 148, 8, 50, 36), "Fit", Style::Normal) {
            self.set_zoom(3);
        }
        let title = if self.name.is_empty() { String::from("PDF") } else { format!("{} – PDF", self.name) };
        if title != self.title {
            self.ui.window().set_title(&title);
            self.title = title;
        }
        self.ui.present();
    }
}

/// Copies a page's pixels to the window at (x, y), below `top`.
fn blit(window: &mut Window, pixels: &[u32], width: usize, height: usize, x: i32, y: i32, top: i32) {
    let (window_width, window_height) = (window.width() as i32, window.height() as i32);
    let out = window.pixels();
    for row in 0..height as i32 {
        let wy = y + row;
        if wy < top || wy >= window_height {
            continue;
        }
        let from = (x.max(0) - x) as usize;
        let to = ((window_width - x).min(width as i32)).max(0) as usize;
        if from >= to {
            continue;
        }
        let source = &pixels[row as usize * width + from..row as usize * width + to];
        let start = (wy * window_width + x + from as i32) as usize;
        out[start..start + source.len()].copy_from_slice(source);
    }
}
