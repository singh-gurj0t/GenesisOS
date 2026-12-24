//! Task Manager: what Genesis is doing, the way Windows' Task Manager
//! shows it, in the Glass look. A glass sidebar picks the page:
//!
//! - **Processes**: each app and each part of Genesis, with its share of
//!   the processor and its memory, shaded more strongly the more it uses.
//!   End task (or Delete) stops the chosen app.
//! - **Performance**: the processor, memory, disks and network, each with
//!   a minute of history as a graph, and their figures.
//! - **Details**: every thread, with its number, state, core, share of the
//!   processor and processor time.
//! - **System**: the hardware Genesis found, and Genesis itself.
//!
//! Figures come from counters the kernel keeps: timer ticks per thread and
//! per core (each tick goes to whatever is running then), each program's
//! pages, and bytes through the disks and the network card. They're read
//! once a second, and the differences make the rates.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;

use super::apps::{Action, App};
use super::icons::{self, Icon, Symbol};
use super::surface::{BODY, BODY_STRONG, CAPTION, Color, SUBTITLE, Surface, UI, WHITE, corners};
use super::theme::{RADIUS, SMALL_RADIUS, palette};
use crate::block::{READ_BYTES, SECTOR_SIZE, WRITTEN_BYTES};
use crate::scheduler::{self, State, ThreadId, ThreadInfo};
use crate::{console, cpu, heap, interrupts, keyboard, memory, net, pci, process, smp, storage};

/// The glass sidebar's width, and where its pages are.
const SIDEBAR: i32 = 188;
const NAV_TOP: i32 = 18;
const NAV_ROW: i32 = 40;
/// Where a page's content starts, below its title.
const CONTENT_TOP: i32 = 62;
/// A row in the tables.
const ROW: i32 = 30;
/// Seconds the graphs remember.
const HISTORY: usize = 60;
/// The second colour in graphs (writes, sends), beside the accent.
const ORANGE: Color = Color(255, 149, 0);

type Rect = (i32, i32, i32, i32);
/// A thread, told apart from a later one given the same number.
type Who = (ThreadId, u64);

fn inside((x, y, w, h): Rect, px: i32, py: i32) -> bool {
    (x..x + w).contains(&px) && (y..y + h).contains(&py)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Processes,
    Performance,
    Details,
    System,
}

const PAGES: [(Page, &str, Symbol); 4] = [
    (Page::Processes, "Processes", Symbol::Rows),
    (Page::Performance, "Performance", Symbol::Pulse),
    (Page::Details, "Details", Symbol::List),
    (Page::System, "System", Symbol::Chip),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Resource {
    Processor,
    Memory,
    Disk,
    Network,
}

/// What the tables are sorted by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    Id,
    Cpu,
    CpuTime,
    Memory,
}

/// The kernel's counters, as read at one moment.
struct Reading {
    /// When, in timer ticks.
    at: u64,
    /// Each core's ticks, and how many of them it was busy.
    cores: Vec<(u64, u64)>,
    /// Each thread's ticks on a processor.
    threads: Vec<(Who, u64)>,
    /// Bytes read from and written to disks, and received and sent.
    disk: (u64, u64),
    network: (u64, u64),
}

impl Reading {
    fn now() -> Reading {
        let cores = smp::cpus().map(|core| (core.ticks.load(Relaxed), core.busy_ticks.load(Relaxed))).collect();
        let threads = scheduler::snapshot().into_iter().flatten().map(|t| ((t.id, t.started), t.cpu_ticks)).collect();
        Reading {
            at: interrupts::ticks(),
            cores,
            threads,
            disk: (READ_BYTES.load(Relaxed), WRITTEN_BYTES.load(Relaxed)),
            network: net::with(|net| (net.received_bytes, net.sent_bytes)).unwrap_or_default(),
        }
    }
}

/// What the last two readings say.
#[derive(Default)]
struct Figures {
    /// The whole processor's use, and each core's, in tenths of a percent.
    cpu: u32,
    cores: Vec<u32>,
    /// Each thread's share of the whole processor, in tenths of a percent.
    threads: Vec<(Who, u32)>,
    /// Bytes a second: read from the disks, written to them, received and
    /// sent on the network.
    read: u64,
    written: u64,
    received: u64,
    sent: u64,
}

/// A minute of figures, a second apart, the newest last.
#[derive(Default)]
struct History {
    /// Tenths of a percent.
    cpu: VecDeque<u64>,
    memory: VecDeque<u64>,
    /// Bytes a second.
    read: VecDeque<u64>,
    written: VecDeque<u64>,
    received: VecDeque<u64>,
    sent: VecDeque<u64>,
}

fn remember(series: &mut VecDeque<u64>, value: u64) {
    series.push_back(value);
    if series.len() > HISTORY {
        series.pop_front();
    }
}

/// What stays the same while Genesis runs, looked up once.
struct Hardware {
    processor: String,
    base_mhz: Option<u32>,
    graphics: Vec<String>,
    sound: Vec<String>,
    usb: Vec<String>,
    wifi: Vec<String>,
}

impl Hardware {
    fn find() -> Hardware {
        let devices = pci::devices();
        let named = |class: u8, describe: &dyn Fn(&pci::Device) -> String| -> Vec<String> {
            devices.iter().filter(|d| d.class == class).map(describe).collect()
        };
        Hardware {
            processor: cpu::brand().unwrap_or_else(|| String::from("An x86-64 processor")),
            base_mhz: cpu::base_mhz(),
            graphics: named(0x03, &|d| format!("{} graphics", vendor(d.vendor))),
            sound: named(0x04, &|d| match d.subclass {
                0x03 => format!("{} High Definition Audio", vendor(d.vendor)),
                _ => format!("{} sound", vendor(d.vendor)),
            }),
            wifi: devices
                .iter()
                .filter(|d| (d.class, d.subclass) == (0x02, 0x80))
                .map(|d| match (d.vendor, genesis_wifi::chip::name(d.device)) {
                    (0x8086, Some(name)) => format!("{name} (no driver yet)"),
                    (vendor_id, _) => format!("{} Wi-Fi (no driver yet)", vendor(vendor_id)),
                })
                .collect(),
            usb: devices
                .iter()
                .filter(|d| (d.class, d.subclass) == (0x0C, 0x03))
                .map(|d| match d.interface {
                    0x30 => String::from("USB 3 (xHCI)"),
                    0x20 => String::from("USB 2 (EHCI)"),
                    0x10 => String::from("USB 1 (OHCI)"),
                    _ => String::from("USB 1 (UHCI)"),
                })
                .collect(),
        }
    }
}

/// Who made a PCI device, by its vendor number.
fn vendor(id: u16) -> &'static str {
    match id {
        0x8086 => "Intel",
        0x10DE => "NVIDIA",
        0x1002 | 0x1022 => "AMD",
        0x10EC => "Realtek",
        0x14E4 => "Broadcom",
        0x14C3 => "MediaTek",
        0x168C | 0x17CB => "Qualcomm",
        0x1234 | 0x1B36 => "QEMU",
        0x1AF4 => "VirtIO",
        0x15AD => "VMware",
        0x80EE => "VirtualBox",
        _ => "Unknown",
    }
}

/// Tenths of a percent, as people read them: "0%", "0.4%", "12%".
fn percent(tenths: u32) -> String {
    match tenths {
        0 => String::from("0%"),
        1..100 => format!("{}.{}%", tenths / 10, tenths % 10),
        _ => format!("{}%", (tenths + 5) / 10),
    }
}

/// A number of bytes: "512 KB", "12.4 MB", "7.8 GB".
fn bytes(n: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    let tenths = |unit: u64| n * 10 / unit;
    match n {
        0..KB => format!("{n} bytes"),
        KB..MB => format!("{} KB", n / KB),
        MB..GB if tenths(MB) < 1000 => format!("{}.{} MB", tenths(MB) / 10, tenths(MB) % 10),
        MB..GB => format!("{} MB", n / MB),
        _ => format!("{}.{} GB", tenths(GB) / 10, tenths(GB) % 10),
    }
}

fn rate(n: u64) -> String {
    match n {
        0 => String::from("0 KB/s"),
        1..1024 => String::from("1 KB/s"),
        _ => format!("{}/s", bytes(n)),
    }
}

/// Milliseconds as "1:02:03".
fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// A rate graph's top: the next round number of KB/s above `value`.
fn graph_top(value: u64) -> u64 {
    let kb = value.div_ceil(1024).max(1);
    let mut step = 1;
    loop {
        for scale in [1, 2, 5] {
            if scale * step >= kb {
                return scale * step * 1024;
            }
        }
        step *= 10;
    }
}

/// What to call a thread.
fn friendly(thread: &ThreadInfo) -> String {
    let name = thread.name();
    if thread.idle {
        return format!("System idle (CPU {})", name.trim_start_matches("idle "));
    }
    let known = match name {
        "desktop" => "Desktop and windows",
        "network" => "Network",
        "audio" => "Sound",
        "shell" => "Shell (terminal)",
        "touchpad" => "Touchpad",
        _ => "",
    };
    if !known.is_empty() {
        return String::from(known);
    }
    let mut friendly = String::from(name);
    if let Some(first) = friendly.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    friendly
}

/// A shorter name, for the Details table, with how many threads an app
/// has if it has more than one.
fn short_name(thread: &ThreadInfo) -> String {
    let name = thread.name();
    match name {
        _ if thread.idle => format!("Idle, CPU {}", name.trim_start_matches("idle ")),
        "audio" => String::from("Sound"),
        _ => {
            let mut short = String::from(name);
            if let Some(first) = short.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            if thread.threads > 1 {
                short.push_str(&format!(" ({} threads)", thread.threads));
            }
            short
        }
    }
}

fn status(thread: &ThreadInfo) -> &'static str {
    // An app is running while any of its threads is.
    if thread.busy_threads > 0 && !matches!(thread.state, State::Exited { .. }) {
        return "Running";
    }
    match thread.state {
        State::Running | State::Ready => "Running",
        State::Blocked => "Waiting",
        State::Sleeping { .. } => "Sleeping",
        State::Exited { .. } => "Ending",
    }
}

/// A line in the Processes table.
enum Line {
    Group(String),
    Thread(ThreadInfo),
}

pub struct TaskManager {
    page: Page,
    resource: Resource,
    sort: Sort,
    selected: Option<Who>,
    hovered_page: Option<usize>,
    hovered_row: Option<Who>,
    /// The first row the tables show.
    first_row: usize,
    /// What happened when an app was last ended.
    status: Option<String>,
    last: Reading,
    figures: Figures,
    history: History,
    hardware: Hardware,
    width: i32,
    height: i32,
    // What was where, as last drawn, for clicks.
    rows: Vec<(Rect, Who)>,
    headers: Vec<(Rect, Sort)>,
    tiles: Vec<(Rect, Resource)>,
    end_button: Option<Rect>,
    visible_rows: usize,
    total_rows: usize,
}

impl TaskManager {
    pub fn new() -> TaskManager {
        TaskManager {
            page: Page::Processes,
            resource: Resource::Processor,
            sort: Sort::Cpu,
            selected: None,
            hovered_page: None,
            hovered_row: None,
            first_row: 0,
            status: None,
            last: Reading::now(),
            figures: Figures::default(),
            history: History::default(),
            hardware: Hardware::find(),
            width: 0,
            height: 0,
            rows: Vec::new(),
            headers: Vec::new(),
            tiles: Vec::new(),
            end_button: None,
            visible_rows: 0,
            total_rows: 0,
        }
    }

    /// Reads the counters again, and works out what changed since last time.
    fn sample(&mut self) {
        let now = Reading::now();
        let before = &self.last;
        let elapsed = now.at.saturating_sub(before.at).max(1);
        let (mut all_ticks, mut all_busy) = (0, 0);
        self.figures.cores = now
            .cores
            .iter()
            .enumerate()
            .map(|(i, &(ticks, busy))| {
                let (ticks_before, busy_before) = before.cores.get(i).copied().unwrap_or((ticks, busy));
                let (ticks, busy) = (ticks.saturating_sub(ticks_before), busy.saturating_sub(busy_before));
                all_ticks += ticks;
                all_busy += busy;
                (busy * 1000 / ticks.max(1)) as u32
            })
            .collect();
        self.figures.cpu = (all_busy * 1000 / all_ticks.max(1)) as u32;
        self.figures.threads = now
            .threads
            .iter()
            .map(|&(who, ticks)| {
                let ticks_before = before.threads.iter().find(|(w, _)| *w == who).map_or(0, |&(_, t)| t);
                (who, (ticks.saturating_sub(ticks_before) * 1000 / all_ticks.max(1)).min(1000) as u32)
            })
            .collect();
        let per_second = |now: u64, then: u64| now.saturating_sub(then) * interrupts::TIMER_HZ / elapsed;
        self.figures.read = per_second(now.disk.0, before.disk.0);
        self.figures.written = per_second(now.disk.1, before.disk.1);
        self.figures.received = per_second(now.network.0, before.network.0);
        self.figures.sent = per_second(now.network.1, before.network.1);
        let ram = memory::stats();
        remember(&mut self.history.cpu, self.figures.cpu as u64);
        remember(&mut self.history.memory, (ram.total - ram.free) * 1000 / ram.total.max(1));
        remember(&mut self.history.read, self.figures.read);
        remember(&mut self.history.written, self.figures.written);
        remember(&mut self.history.received, self.figures.received);
        remember(&mut self.history.sent, self.figures.sent);
        self.last = now;
    }

    /// A thread's share of the processor in the last second, in tenths of
    /// a percent.
    fn share(&self, who: Who) -> u32 {
        self.figures.threads.iter().find(|(w, _)| *w == who).map_or(0, |&(_, share)| share)
    }

    /// One line for each app (its first thread, which stands for all its
    /// threads: see `scheduler::snapshot`) and each of Genesis's threads.
    fn threads() -> Vec<ThreadInfo> {
        scheduler::snapshot().into_iter().flatten().filter(|t| !t.worker && !matches!(t.state, State::Exited { .. })).collect()
    }

    /// Every thread there is, apps' threads included.
    fn all_threads(lines: &[ThreadInfo]) -> usize {
        lines.iter().map(|t| t.threads).sum()
    }

    fn sorted(&self, mut threads: Vec<ThreadInfo>) -> Vec<ThreadInfo> {
        match self.sort {
            Sort::Name => threads.sort_by_cached_key(|t| friendly(t).to_ascii_lowercase()),
            Sort::Id => threads.sort_by_key(|t| t.id),
            Sort::Cpu => threads.sort_by_key(|t| (core::cmp::Reverse(self.share((t.id, t.started))), friendly(t).to_ascii_lowercase())),
            Sort::CpuTime => threads.sort_by_key(|t| (core::cmp::Reverse(t.cpu_ticks), t.id)),
            Sort::Memory => threads.sort_by_key(|t| (core::cmp::Reverse(t.memory), friendly(t).to_ascii_lowercase())),
        }
        threads
    }

    /// The app chosen in a table, if it's still running.
    fn selected_app(&self) -> Option<ThreadInfo> {
        let who = self.selected?;
        TaskManager::threads().into_iter().find(|t| (t.id, t.started) == who && t.program)
    }

    fn end_task(&mut self) {
        let Some(app) = self.selected_app() else { return };
        self.status = Some(match scheduler::kill(app.id) {
            Ok(_) => format!("Ended {}.", friendly(&app)),
            Err(problem) => format!("Couldn't end it: {problem}."),
        });
        self.selected = None;
    }

    // Drawing.

    fn page_title(&self, surface: &mut Surface, title: &str) {
        surface.draw_text(SIDEBAR + 24, 16, title, SUBTITLE, palette().text, None);
    }

    fn footer(&self, surface: &mut Surface, text: &str) {
        surface.draw_text(SIDEBAR + 24, self.height - 26, text, CAPTION, palette().text_secondary, None);
    }

    /// The End task button, top right; live while an app is chosen.
    fn end_button(&mut self, surface: &mut Surface) {
        let p = palette();
        let label = "End task";
        let w = UI.width(label) as i32 + 36;
        let rect @ (x, y, _, h) = (self.width - 20 - w, 14, w, 32);
        let live = self.selected_app().is_some();
        if live {
            surface.fill_round_rect(x, y, w, h, SMALL_RADIUS, p.accent);
            surface.draw_text(x + 18, UI.centered_top(y, h), label, UI, WHITE, None);
            self.end_button = Some(rect);
        } else {
            surface.round_rect(x, y, w, h, SMALL_RADIUS, p.hover, if p.dark { 14 } else { 10 }, corners::ALL);
            surface.round_outline(x, y, w, h, SMALL_RADIUS, p.stroke, 255);
            surface.draw_text(x + 18, UI.centered_top(y, h), label, UI, p.text_tertiary, None);
        }
    }

    /// A column heading, which sorts by it when clicked (if `sort` says by
    /// what). `right` aligns it to the right of its column.
    #[allow(clippy::too_many_arguments)]
    fn heading(&mut self, surface: &mut Surface, (x, y, w, h): Rect, label: &str, total: Option<&str>, sort: Option<Sort>, right: bool) {
        let p = palette();
        let color = if sort.is_some_and(|s| s == self.sort) { p.accent } else { p.text_secondary };
        let place = |text: &str, font: super::surface::Font| if right { x + w - 10 - font.width(text) as i32 } else { x + 10 };
        if let Some(total) = total {
            surface.draw_text(place(total, BODY_STRONG), y + 2, total, BODY_STRONG, p.text, None);
        }
        surface.draw_text(place(label, CAPTION), y + h - 20, label, CAPTION, color, None);
        if let Some(sort) = sort {
            self.headers.push(((x, y, w, h), sort));
        }
    }

    /// Shading that's stronger the more of something a row uses
    /// (`share` in tenths of a percent).
    fn heat(surface: &mut Surface, (x, y, w, h): Rect, share: u32) {
        if share > 0 {
            let amount = (18 + share * 150 / 1000).min(170) as u8;
            surface.blend_rect(x, y, w, h, palette().accent, amount);
        }
    }

    /// The row's highlight: chosen, or under the mouse.
    fn row_background(&self, surface: &mut Surface, (x, y, w, h): Rect, who: Who) {
        let p = palette();
        if self.selected == Some(who) {
            surface.round_rect(x, y + 1, w, h - 2, SMALL_RADIUS, p.accent, if p.dark { 64 } else { 40 }, corners::ALL);
        } else if self.hovered_row == Some(who) {
            surface.round_rect(x, y + 1, w, h - 2, SMALL_RADIUS, p.hover, if p.dark { 18 } else { 12 }, corners::ALL);
        }
    }

    fn row_icon(surface: &mut Surface, thread: &ThreadInfo, x: i32, y: i32) {
        if thread.program {
            return icons::draw(surface, Icon::for_program(thread.name()), x, y, 20);
        }
        if thread.name() == "shell" {
            return icons::draw(surface, Icon::Terminal, x, y, 20);
        }
        let symbol = match thread.name() {
            "desktop" => Symbol::Windows,
            "network" => Symbol::Network,
            "audio" => Symbol::Speaker(2),
            _ => Symbol::Chip,
        };
        icons::symbol(surface, symbol, x + 2, y + 2, 16, palette().text_secondary);
    }

    fn scrollbar(&self, surface: &mut Surface, top: i32, height: i32) {
        if self.total_rows <= self.visible_rows || self.visible_rows == 0 {
            return;
        }
        let x = self.width - 9;
        let thumb = (height as usize * self.visible_rows / self.total_rows).max(24) as i32;
        let at = top + ((height - thumb) as usize * self.first_row / (self.total_rows - self.visible_rows)) as i32;
        surface.fill_round_rect(x, at, 4, thumb, 2, palette().text_tertiary);
    }

    fn paint_processes(&mut self, surface: &mut Surface) {
        let p = palette();
        self.page_title(surface, "Processes");
        self.end_button(surface);
        let (left, right) = (SIDEBAR + 16, self.width - 18);
        let threads: Vec<ThreadInfo> = TaskManager::threads().into_iter().filter(|t| !t.idle).collect();
        let (apps, genesis): (Vec<_>, Vec<_>) = threads.into_iter().partition(|t| t.program);
        let (app_count, genesis_count) = (apps.len(), genesis.len());

        // Columns, from the right: memory, the processor, the state; the
        // name gets the rest.
        let memory_x = right - 104;
        let cpu_x = memory_x - 80;
        let status_x = cpu_x - 108;
        let y = CONTENT_TOP;
        let ram = memory::stats();
        let used = ram.total - ram.free;
        self.heading(surface, (left, y, status_x - left, 44), "Name", None, Some(Sort::Name), false);
        self.heading(surface, (status_x, y, cpu_x - status_x, 44), "Status", None, None, false);
        self.heading(surface, (cpu_x, y, 80, 44), "CPU", Some(&percent(self.figures.cpu)), Some(Sort::Cpu), true);
        let memory_total = percent((used * 1000 / ram.total.max(1)) as u32);
        self.heading(surface, (memory_x, y, 104, 44), "Memory", Some(&memory_total), Some(Sort::Memory), true);
        surface.fill_rect(left, y + 46, right - left, 1, p.stroke);

        let mut lines = Vec::new();
        lines.push(Line::Group(format!("Apps ({app_count})")));
        lines.extend(self.sorted(apps).into_iter().map(Line::Thread));
        lines.push(Line::Group(format!("Genesis ({genesis_count})")));
        lines.extend(self.sorted(genesis).into_iter().map(Line::Thread));
        let top = y + 52;
        let bottom = self.height - 40;
        self.visible_rows = ((bottom - top) / ROW).max(1) as usize;
        self.total_rows = lines.len();
        self.first_row = self.first_row.min(self.total_rows.saturating_sub(self.visible_rows));
        for (i, line) in lines.iter().skip(self.first_row).take(self.visible_rows).enumerate() {
            let row_y = top + i as i32 * ROW;
            let thread = match line {
                Line::Group(name) => {
                    surface.draw_text(left + 10, BODY_STRONG.centered_top(row_y, ROW) + 2, name, BODY_STRONG, p.text_secondary, None);
                    continue;
                }
                Line::Thread(thread) => thread,
            };
            let who = (thread.id, thread.started);
            let row = (left, row_y, right - left, ROW);
            self.row_background(surface, row, who);
            TaskManager::heat(surface, (cpu_x, row_y + 1, 80, ROW - 2), self.share(who));
            if thread.program {
                TaskManager::heat(surface, (memory_x, row_y + 1, 104, ROW - 2), (thread.memory * 1000 / ram.total.max(1)) as u32);
            }
            TaskManager::row_icon(surface, thread, left + 12, row_y + 5);
            let name = BODY.ellipsize(&friendly(thread), (status_x - left - 52).max(20) as usize);
            surface.draw_text(left + 42, BODY.centered_top(row_y, ROW), &name, BODY, p.text, None);
            surface.draw_text(status_x + 10, BODY.centered_top(row_y, ROW), status(thread), BODY, p.text_secondary, None);
            let cpu = percent(self.share(who));
            surface.draw_text(cpu_x + 80 - 10 - BODY.width(&cpu) as i32, BODY.centered_top(row_y, ROW), &cpu, BODY, p.text, None);
            let (memory, color) = if thread.program { (bytes(thread.memory), p.text) } else { (String::from("—"), p.text_tertiary) };
            surface.draw_text(memory_x + 104 - 10 - BODY.width(&memory) as i32, BODY.centered_top(row_y, ROW), &memory, BODY, color, None);
            self.rows.push((row, who));
        }
        self.scrollbar(surface, top, bottom - top);
        let total = TaskManager::all_threads(&TaskManager::threads());
        let apps = if app_count == 1 { String::from("1 app") } else { format!("{app_count} apps") };
        let summary = format!("{apps} and {genesis_count} parts of Genesis running, {total} threads in all");
        let footer = self.status.clone().unwrap_or(summary);
        self.footer(surface, &footer);
    }

    fn paint_details(&mut self, surface: &mut Surface) {
        let p = palette();
        self.page_title(surface, "Details");
        self.end_button(surface);
        let (left, right) = (SIDEBAR + 16, self.width - 18);
        let memory_x = right - 84;
        let time_x = memory_x - 76;
        let cpu_x = time_x - 58;
        let core_x = cpu_x - 46;
        let status_x = core_x - 86;
        let id_x = status_x - 42;
        let y = CONTENT_TOP;
        self.heading(surface, (left, y, id_x - left, 32), "Name", None, Some(Sort::Name), false);
        self.heading(surface, (id_x, y, 42, 32), "ID", None, Some(Sort::Id), true);
        self.heading(surface, (status_x, y, 86, 32), "Status", None, None, false);
        self.heading(surface, (core_x, y, 46, 32), "Core", None, None, true);
        self.heading(surface, (cpu_x, y, 58, 32), "CPU", None, Some(Sort::Cpu), true);
        self.heading(surface, (time_x, y, 76, 32), "CPU time", None, Some(Sort::CpuTime), true);
        self.heading(surface, (memory_x, y, 84, 32), "Memory", None, Some(Sort::Memory), true);
        surface.fill_rect(left, y + 34, right - left, 1, p.stroke);

        let threads = self.sorted(TaskManager::threads());
        let top = y + 40;
        let bottom = self.height - 40;
        self.visible_rows = ((bottom - top) / ROW).max(1) as usize;
        self.total_rows = threads.len();
        self.first_row = self.first_row.min(self.total_rows.saturating_sub(self.visible_rows));
        for (i, thread) in threads.iter().skip(self.first_row).take(self.visible_rows).enumerate() {
            let row_y = top + i as i32 * ROW;
            let who = (thread.id, thread.started);
            let row = (left, row_y, right - left, ROW);
            self.row_background(surface, row, who);
            let text_y = BODY.centered_top(row_y, ROW);
            let name = BODY.ellipsize(&short_name(thread), (id_x - left - 14).max(20) as usize);
            surface.draw_text(left + 10, text_y, &name, BODY, p.text, None);
            let cells = [
                (id_x, 42, format!("{}", thread.id)),
                (core_x, 46, thread.cpu.map_or(String::from("—"), |c| format!("{c}"))),
                (cpu_x, 58, percent(self.share(who))),
                (time_x, 76, clock(thread.cpu_ticks * 1000 / interrupts::TIMER_HZ)),
                (memory_x, 84, if thread.program { bytes(thread.memory) } else { String::from("—") }),
            ];
            for (x, w, text) in cells {
                surface.draw_text(x + w - 10 - BODY.width(&text) as i32, text_y, &text, BODY, p.text_secondary, None);
            }
            surface.draw_text(status_x + 10, text_y, status(thread), BODY, p.text_secondary, None);
            self.rows.push((row, who));
        }
        self.scrollbar(surface, top, bottom - top);
        let total = TaskManager::all_threads(&threads);
        let footer = self.status.clone().unwrap_or_else(|| format!("{total} threads: each app has one or more, and Genesis has its own"));
        self.footer(surface, &footer);
    }

    fn paint_performance(&mut self, surface: &mut Surface) {
        let p = palette();
        self.page_title(surface, "Performance");
        let (left, right) = (SIDEBAR + 16, self.width - 18);
        let ram = memory::stats();
        let used = ram.total - ram.free;

        // A tile for each, with its last minute in small.
        let gap = 10;
        let tile_w = (right - left - 3 * gap) / 4;
        let (tile_y, tile_h) = (CONTENT_TOP, 98);
        let tiles = [
            (Resource::Processor, "CPU", format!("{} · {} cores", percent(self.figures.cpu), self.figures.cores.len())),
            (Resource::Memory, "Memory", format!("{} · {}", percent((used * 1000 / ram.total.max(1)) as u32), bytes(used))),
            (Resource::Disk, "Disk", rate(self.figures.read + self.figures.written)),
            (Resource::Network, "Ethernet", rate(self.figures.received + self.figures.sent)),
        ];
        for (i, (resource, name, summary)) in tiles.into_iter().enumerate() {
            let x = left + i as i32 * (tile_w + gap);
            let rect = (x, tile_y, tile_w, tile_h);
            if resource == self.resource {
                surface.round_rect(x, tile_y, tile_w, tile_h, RADIUS, p.accent, if p.dark { 38 } else { 24 }, corners::ALL);
                surface.round_outline(x, tile_y, tile_w, tile_h, RADIUS, p.accent, 255);
            } else {
                surface.fill_round_rect(x, tile_y, tile_w, tile_h, RADIUS, p.card);
                surface.round_outline(x, tile_y, tile_w, tile_h, RADIUS, p.stroke, 255);
            }
            surface.draw_text(x + 12, tile_y + 10, name, BODY_STRONG, p.text, None);
            let summary = CAPTION.ellipsize(&summary, (tile_w - 24).max(10) as usize);
            surface.draw_text(x + 12, tile_y + 32, &summary, CAPTION, p.text_secondary, None);
            let spark = (x + 12, tile_y + 56, tile_w - 24, 30);
            match resource {
                Resource::Processor => graph(surface, spark, &[(&self.history.cpu, p.accent)], 1000, false),
                Resource::Memory => graph(surface, spark, &[(&self.history.memory, p.accent)], 1000, false),
                Resource::Disk => {
                    let top = graph_top(self.history.read.iter().chain(&self.history.written).copied().max().unwrap_or(0));
                    graph(surface, spark, &[(&self.history.read, p.accent), (&self.history.written, ORANGE)], top, false);
                }
                Resource::Network => {
                    let top = graph_top(self.history.received.iter().chain(&self.history.sent).copied().max().unwrap_or(0));
                    graph(surface, spark, &[(&self.history.received, p.accent), (&self.history.sent, ORANGE)], top, false);
                }
            }
            self.tiles.push((rect, resource));
        }

        // The chosen one, big: its name, a graph, and its figures.
        let y = tile_y + tile_h + 22;
        let (name, about) = match self.resource {
            Resource::Processor => ("CPU", self.hardware.processor.clone()),
            Resource::Memory => ("Memory", format!("{} in all", bytes(ram.total))),
            Resource::Disk => ("Disk", storage::disks().first().map_or(String::from("No disks"), |d| d.model.clone())),
            Resource::Network => match net::with(|n| (n.card().0, n.through_phone(), n.through_wifi())) {
                Some((card, _, true)) => ("Wi-Fi", card),
                Some((card, true, _)) => ("Phone (USB)", card),
                Some((card, false, _)) => ("Ethernet", card),
                None => ("Ethernet", String::from("No network card")),
            },
        };
        surface.draw_text(left, y, name, SUBTITLE, p.text, None);
        let about = BODY.ellipsize(&about, (right - left - 160).max(20) as usize);
        surface.draw_text(right - BODY.width(&about) as i32, y + 6, &about, BODY, p.text_secondary, None);
        let graph_y = y + 54;
        // (The processor's page keeps room below for a bar for each core.)
        let below = if self.resource == Resource::Processor { 236 } else { 170 };
        let graph_h = (self.height - graph_y - below).clamp(90, 240);
        let area = (left, graph_y, right - left, graph_h);
        let (label, top, top_label) = match self.resource {
            Resource::Processor => ("% Utilization", 1000, String::from("100%")),
            Resource::Memory => ("Memory in use", 1000, bytes(ram.total)),
            Resource::Disk => {
                let top = graph_top(self.history.read.iter().chain(&self.history.written).copied().max().unwrap_or(0));
                ("Read (blue) and written (orange) a second", top, rate(top))
            }
            Resource::Network => {
                let top = graph_top(self.history.received.iter().chain(&self.history.sent).copied().max().unwrap_or(0));
                ("Received (blue) and sent (orange) a second", top, rate(top))
            }
        };
        surface.draw_text(left, graph_y - 20, label, CAPTION, p.text_secondary, None);
        surface.draw_text(right - CAPTION.width(&top_label) as i32, graph_y - 20, &top_label, CAPTION, p.text_secondary, None);
        match self.resource {
            Resource::Processor => graph(surface, area, &[(&self.history.cpu, p.accent)], top, true),
            Resource::Memory => graph(surface, area, &[(&self.history.memory, p.accent)], top, true),
            Resource::Disk => graph(surface, area, &[(&self.history.read, p.accent), (&self.history.written, ORANGE)], top, true),
            Resource::Network => graph(surface, area, &[(&self.history.received, p.accent), (&self.history.sent, ORANGE)], top, true),
        }
        surface.draw_text(left, graph_y + graph_h + 4, "60 seconds", CAPTION, p.text_tertiary, None);
        surface.draw_text(right - CAPTION.width("0") as i32, graph_y + graph_h + 4, "0", CAPTION, p.text_tertiary, None);

        let figures_y = graph_y + graph_h + 30;
        let figures = self.figures_for(self.resource);
        let column_w = ((right - left) / 4).max(110);
        for (i, (label, value)) in figures.iter().enumerate() {
            let (column, row) = (i as i32 % 4, i as i32 / 4);
            let (x, y) = (left + column * column_w, figures_y + row * 46);
            if y + 40 > self.height - 8 {
                break;
            }
            surface.draw_text(x, y, label, CAPTION, p.text_secondary, None);
            let value = BODY_STRONG.ellipsize(value, (column_w - 12) as usize);
            surface.draw_text(x, y + 16, &value, BODY_STRONG, p.text, None);
        }
        // Each core, as a bar: how busy it was in the last second.
        if self.resource == Resource::Processor {
            let rows = figures.len().div_ceil(4) as i32;
            let bars_y = figures_y + rows * 46 + 4;
            let bar_h = (self.height - bars_y - 30).min(44);
            if bar_h >= 16 {
                surface.draw_text(left, bars_y, "Each core", CAPTION, p.text_secondary, None);
                let count = self.figures.cores.len().max(1) as i32;
                let bar_w = ((right - left - 80) / count - 6).clamp(6, 28);
                for (i, &use_) in self.figures.cores.iter().enumerate() {
                    let x = left + 80 + i as i32 * (bar_w + 6);
                    surface.fill_round_rect(x, bars_y, bar_w, bar_h, 3, p.track);
                    let filled = (bar_h as u32 * use_ / 1000).max(if use_ > 0 { 2 } else { 0 }) as i32;
                    if filled > 0 {
                        surface.fill_round_rect(x, bars_y + bar_h - filled, bar_w, filled, 3, p.accent);
                    }
                }
            }
        }
    }

    /// The figures under the big graph.
    fn figures_for(&self, resource: Resource) -> Vec<(&'static str, String)> {
        let threads = TaskManager::threads();
        let up = clock(interrupts::ticks() * 1000 / interrupts::TIMER_HZ);
        match resource {
            Resource::Processor => {
                let apps = threads.iter().filter(|t| t.program).count();
                let genesis = threads.iter().filter(|t| !t.program && !t.idle).count();
                let speed = self.hardware.base_mhz.map_or(String::from("Unknown"), |mhz| format!("{}.{:02} GHz", mhz / 1000, mhz % 1000 / 10));
                alloc::vec![
                    ("Utilization", percent(self.figures.cpu)),
                    ("Base speed", speed),
                    ("Cores running", format!("{}", self.figures.cores.len().max(smp::cpus().count()))),
                    ("Up time", up),
                    ("Processes", format!("{}", apps + genesis)),
                    ("Threads", format!("{}", threads.len())),
                    ("Apps", format!("{apps}")),
                    ("Busiest core", percent(self.figures.cores.iter().copied().max().unwrap_or(0))),
                ]
            }
            Resource::Memory => {
                let ram = memory::stats();
                let apps: u64 = threads.iter().filter(|t| t.program).map(|t| t.memory).sum();
                alloc::vec![
                    ("In use", bytes(ram.total - ram.free)),
                    ("Available", bytes(ram.free)),
                    ("Total", bytes(ram.total)),
                    ("Kernel heap", bytes(heap::stats().used as u64)),
                    ("Apps", bytes(apps)),
                    ("Used", percent(((ram.total - ram.free) * 1000 / ram.total.max(1)) as u32)),
                ]
            }
            Resource::Disk => {
                let mut figures = alloc::vec![
                    ("Reading", rate(self.figures.read)),
                    ("Writing", rate(self.figures.written)),
                    ("Read since start", bytes(READ_BYTES.load(Relaxed))),
                    ("Written since start", bytes(WRITTEN_BYTES.load(Relaxed))),
                ];
                for disk in storage::disks().iter().take(4) {
                    let size = disk.device.sectors() * SECTOR_SIZE as u64;
                    figures.push(("Drive", format!("{} · {}", disk.model, bytes(size))));
                }
                figures
            }
            Resource::Network => {
                let status = net::with(|n| (n.config, n.mac, n.link_up(), n.speed(), n.received, n.sent, n.firewall.blocked.tcp + n.firewall.blocked.udp + n.firewall.blocked.pings + n.firewall.blocked.other, n.through_phone()));
                let Some((config, mac, link, speed, received, sent, blocked, phone)) = status else {
                    return alloc::vec![("Network", String::from("No network card found"))];
                };
                let address = config.map_or(String::from("Asking (DHCP)"), |c| net::ip_text(&c.ip));
                alloc::vec![
                    ("Receiving", rate(self.figures.received)),
                    ("Sending", rate(self.figures.sent)),
                    ("Address", address),
                    ("Router", config.map_or(String::from("—"), |c| net::ip_text(&c.gateway))),
                    (if phone { "Link" } else { "Cable" }, match (link, speed, phone) {
                        (true, _, true) => String::from("Through the phone"),
                        (true, Some(speed), false) => format!("Connected, {speed}"),
                        (true, None, false) => String::from("Connected"),
                        (false, _, _) => String::from("Unplugged"),
                    }),
                    ("Hardware address", net::mac_text(&mac)),
                    ("Packets", format!("{received} in, {sent} out")),
                    ("Firewall turned away", format!("{blocked}")),
                ]
            }
        }
    }

    fn paint_system(&mut self, surface: &mut Surface) {
        let p = palette();
        self.page_title(surface, "System");
        let (left, right) = (SIDEBAR + 16, self.width - 18);
        let ram = memory::stats();
        let screen = console::screen_surface();
        let (smep, umip) = cpu::protections();
        let list = |items: &[String]| if items.is_empty() { String::from("None found") } else { items.join(", ") };
        let mut computer: Vec<(&str, String)> = alloc::vec![
            ("Processor", self.hardware.processor.clone()),
            ("Base speed", self.hardware.base_mhz.map_or(String::from("Unknown"), |mhz| format!("{}.{:02} GHz", mhz / 1000, mhz % 1000 / 10))),
            ("Cores running", format!("{}", smp::cpus().count())),
            ("Memory", format!("{} that Genesis can use", bytes(ram.total))),
            ("Display", format!("{} x {} pixels", screen.width, screen.height)),
            ("Graphics", list(&self.hardware.graphics)),
            ("Sound", list(&self.hardware.sound)),
            ("Network", net::with(|n| n.card().0).unwrap_or_else(|| String::from("No card Genesis knows"))),
            ("Wi-Fi", list(&self.hardware.wifi)),
            ("USB", list(&self.hardware.usb)),
        ];
        let disks = storage::disks();
        if disks.is_empty() {
            computer.push(("Storage", String::from("No drives found")));
        }
        for (i, disk) in disks.iter().enumerate() {
            let size = disk.device.sectors() * SECTOR_SIZE as u64;
            computer.push((if i == 0 { "Storage" } else { "" }, format!("{} ({}), {}", disk.model, disk.name, bytes(size))));
        }
        let protections = match (smep, umip) {
            (true, true) => "SMEP and UMIP on; each app in memory of its own",
            (true, false) => "SMEP on; each app in memory of its own",
            (false, true) => "UMIP on; each app in memory of its own",
            (false, false) => "Each app in memory of its own",
        };
        let genesis: Vec<(&str, String)> = alloc::vec![
            ("Version", format!("{} {}", crate::OS_NAME, crate::OS_VERSION)),
            ("Up time", clock(interrupts::ticks() * 1000 / interrupts::TIMER_HZ)),
            ("Programs", format!("{} on the boot drive", process::programs().len())),
            ("Protections", String::from(protections)),
            ("Secure Boot", match crate::FILE_CHECK.get() {
                Some((true, common::boot_info::FileCheck::Matched)) => String::from("On: every file Genesis started is signed"),
                Some((false, common::boot_info::FileCheck::Matched)) => String::from("Off (Genesis's files still match their signatures)"),
                Some((_, common::boot_info::FileCheck::Mismatched)) => String::from("Off, and some files don't match their signatures"),
                _ => String::from("Off (this build isn't signed)"),
            }),
            ("Firewall", String::from("On: no open ports")),
        ];
        let mut y = CONTENT_TOP;
        for (heading, rows) in [("This computer", &computer), ("Genesis", &genesis)] {
            let h = 46 + rows.len() as i32 * 26;
            surface.fill_round_rect(left, y, right - left, h, RADIUS, p.card);
            surface.round_outline(left, y, right - left, h, RADIUS, p.stroke, 255);
            surface.draw_text(left + 16, y + 12, heading, BODY_STRONG, p.text, None);
            for (i, (label, value)) in rows.iter().enumerate() {
                let row_y = y + 40 + i as i32 * 26;
                surface.draw_text(left + 16, row_y, label, BODY, p.text_secondary, None);
                let value = BODY.ellipsize(value, (right - left - 170).max(20) as usize);
                surface.draw_text(left + 154, row_y, &value, BODY, p.text, None);
            }
            y += h + 14;
        }
    }

    fn paint_sidebar(&self, surface: &mut Surface) {
        let p = palette();
        surface.fill_rect(0, 0, SIDEBAR, self.height, p.sidebar);
        surface.fill_rect(SIDEBAR - 1, 0, 1, self.height, p.stroke);
        for (i, (page, label, symbol)) in PAGES.iter().enumerate() {
            let y = NAV_TOP + i as i32 * NAV_ROW;
            let chosen = *page == self.page;
            if chosen {
                surface.round_rect(8, y + 3, SIDEBAR - 16, NAV_ROW - 6, SMALL_RADIUS, p.hover, if p.dark { 40 } else { 24 }, corners::ALL);
                surface.fill_round_rect(9, y + 13, 3, NAV_ROW - 26, 1, p.accent);
            } else if self.hovered_page == Some(i) {
                surface.round_rect(8, y + 3, SIDEBAR - 16, NAV_ROW - 6, SMALL_RADIUS, p.hover, if p.dark { 20 } else { 12 }, corners::ALL);
            }
            icons::symbol(surface, *symbol, 24, y + (NAV_ROW - 18) / 2, 18, if chosen { p.accent } else { p.text_secondary });
            surface.draw_text(54, UI.centered_top(y, NAV_ROW), label, UI, p.text, None);
        }
        // The two figures everyone wants, at the bottom.
        let ram = memory::stats();
        let at = self.height - 64;
        for (i, (label, tenths)) in [("CPU", self.figures.cpu), ("Memory", ((ram.total - ram.free) * 1000 / ram.total.max(1)) as u32)].into_iter().enumerate() {
            let y = at + i as i32 * 26;
            surface.draw_text(20, y, label, CAPTION, p.text_secondary, None);
            let value = percent(tenths);
            surface.draw_text(SIDEBAR - 20 - CAPTION.width(&value) as i32, y, &value, CAPTION, p.text, None);
            surface.fill_round_rect(20, y + 17, SIDEBAR - 40, 4, 2, p.track);
            let filled = ((SIDEBAR - 40) as u32 * tenths / 1000) as i32;
            if filled > 0 {
                surface.fill_round_rect(20, y + 17, filled.max(4), 4, 2, p.accent);
            }
        }
    }

    fn page_at(y: i32) -> Option<usize> {
        let index = usize::try_from((y - NAV_TOP).div_euclid(NAV_ROW)).ok()?;
        (y >= NAV_TOP && index < PAGES.len()).then_some(index)
    }
}

/// A minute of figures as a graph in `area`: the newest on the right, `top`
/// at the top. The first series is shaded underneath. With `grid`, on a
/// card with lines across and down.
fn graph(surface: &mut Surface, (x, y, w, h): Rect, series: &[(&VecDeque<u64>, Color)], top: u64, grid: bool) {
    let p = palette();
    if w < 4 || h < 4 {
        return;
    }
    if grid {
        surface.fill_rect(x, y, w, h, p.card);
        for i in 1..4 {
            surface.fill_rect(x, y + h * i / 4, w, 1, p.stroke);
        }
        for i in 1..6 {
            surface.fill_rect(x + w * i / 6, y, 1, h, p.stroke);
        }
        for (rx, ry, rw, rh) in [(x, y, w, 1), (x, y + h - 1, w, 1), (x, y, 1, h), (x + w - 1, y, 1, h)] {
            surface.fill_rect(rx, ry, rw, rh, p.stroke_strong);
        }
    }
    let top = top.max(1);
    let point = |slot: usize, value: u64| -> (i32, i32) {
        let px = x + (w - 1) * slot as i32 / (HISTORY as i32 - 1);
        let py = y + h - 1 - ((h - 2) as u64 * value.min(top) / top) as i32;
        (px, py)
    };
    for (index, (values, color)) in series.iter().enumerate() {
        let count = values.len().min(HISTORY);
        if count == 0 {
            continue;
        }
        let first_slot = HISTORY - count;
        let points: Vec<(i32, i32)> = values.iter().skip(values.len() - count).enumerate().map(|(i, &v)| point(first_slot + i, v)).collect();
        if index == 0 {
            for pair in points.windows(2) {
                let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
                for px in x0..x1 {
                    let py = y0 + (y1 - y0) * (px - x0) / (x1 - x0).max(1);
                    surface.blend_rect(px, py, 1, y + h - 1 - py, *color, 48);
                }
            }
        }
        for pair in points.windows(2) {
            let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
            surface.line((x0 * 16 + 8, y0 * 16 + 8), (x1 * 16 + 8, y1 * 16 + 8), 22, *color);
        }
        if let Some(&(px, py)) = points.last() {
            surface.fill_circle(px * 16 + 8, py * 16 + 8, 40, *color);
        }
    }
}

impl App for TaskManager {
    fn paint(&mut self, surface: &mut Surface) {
        self.width = surface.width as i32;
        self.height = surface.height as i32;
        surface.fill(palette().layer);
        self.rows.clear();
        self.headers.clear();
        self.tiles.clear();
        self.end_button = None;
        match self.page {
            Page::Processes => self.paint_processes(surface),
            Page::Performance => self.paint_performance(surface),
            Page::Details => self.paint_details(surface),
            Page::System => self.paint_system(surface),
        }
        self.paint_sidebar(surface);
    }

    fn refresh(&mut self, second: bool) -> bool {
        if second {
            self.sample();
        }
        second
    }

    fn click(&mut self, x: i32, y: i32) -> Action {
        if x < SIDEBAR {
            if let Some(index) = TaskManager::page_at(y)
                && PAGES[index].0 != self.page
            {
                self.page = PAGES[index].0;
                self.first_row = 0;
                self.status = None;
                return Action::Repaint;
            }
            return Action::Nothing;
        }
        if self.end_button.is_some_and(|button| inside(button, x, y)) {
            self.end_task();
            return Action::Repaint;
        }
        if let Some(&(_, sort)) = self.headers.iter().find(|(rect, _)| inside(*rect, x, y)) {
            self.sort = sort;
            return Action::Repaint;
        }
        if let Some(&(_, resource)) = self.tiles.iter().find(|(rect, _)| inside(*rect, x, y)) {
            self.resource = resource;
            return Action::Repaint;
        }
        if let Some(&(_, who)) = self.rows.iter().find(|(rect, _)| inside(*rect, x, y)) {
            self.selected = Some(who);
            self.status = None;
            return Action::Repaint;
        }
        Action::Nothing
    }

    fn mouse_move(&mut self, x: i32, y: i32) -> Action {
        let page = if x < SIDEBAR { TaskManager::page_at(y) } else { None };
        let row = self.rows.iter().find(|(rect, _)| inside(*rect, x, y)).map(|&(_, who)| who);
        if (page, row) == (self.hovered_page, self.hovered_row) {
            return Action::Nothing;
        }
        (self.hovered_page, self.hovered_row) = (page, row);
        Action::Repaint
    }

    fn key(&mut self, key: u8) -> Action {
        match key {
            keyboard::DELETE => self.end_task(),
            keyboard::UP | keyboard::DOWN if !self.rows.is_empty() => {
                let at = self.rows.iter().position(|(_, who)| Some(*who) == self.selected);
                let next = match (at, key) {
                    (None, _) => 0,
                    (Some(i), keyboard::UP) => i.saturating_sub(1),
                    (Some(i), _) => (i + 1).min(self.rows.len() - 1),
                };
                self.selected = Some(self.rows[next].1);
            }
            _ => return Action::Nothing,
        }
        Action::Repaint
    }

    fn scroll(&mut self, rows: i32) -> Action {
        let most = self.total_rows.saturating_sub(self.visible_rows);
        let first = (self.first_row as i32 + rows).clamp(0, most as i32) as usize;
        if first == self.first_row {
            return Action::Nothing;
        }
        self.first_row = first;
        Action::Repaint
    }

    fn min_size(&self) -> (usize, usize) {
        (680, 460)
    }
}
