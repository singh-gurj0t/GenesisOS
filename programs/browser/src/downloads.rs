//! Downloads: files that aren't pages, saved to /data/Downloads as they
//! arrive (by the loader's workers, so the window never waits), and the
//! list of them, as Chrome keeps one: genesis://downloads, or
//! Ctrl+Shift+Y (Ctrl+J is the script console here), with each one's
//! progress, speed and time left, and a link to stop it.
//!
//! Genesis's files are held in memory until they're closed, and can't be
//! bigger than 64 MiB yet, so neither can a download.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use genesis_web::url::{self, Url};

use crate::loader::JobId;

pub const FOLDER: &str = "/data/Downloads";
/// The biggest file Genesis can keep (see kernel/src/files.rs).
pub const MAX_SIZE: u64 = 64 << 20;

/// Free memory, in bytes, if the system says.
pub fn free_memory() -> Option<u64> {
    let info = genesis::system_info();
    let field = |name: &str| info.lines().find_map(|line| line.strip_prefix(name)?.trim().parse::<u64>().ok());
    let (total, used) = (field("memory=")?, field("memory_used=")?);
    Some(total.saturating_sub(used) << 20)
}

/// Why a file of `size` bytes can't be downloaded, if it can't: it's
/// bigger than Genesis's files can be, or than free memory can hold while
/// it's saved (a file is kept in memory until it's closed; saving it
/// briefly takes about four times its size: sealed copies, and the
/// clusters it's written from).
pub fn too_big(size: u64) -> Option<String> {
    if size > MAX_SIZE {
        return Some(format!("it's {}, and Genesis's files can only be up to 64 MiB for now", size_text(size)));
    }
    match free_memory() {
        Some(free) if size > free / 5 => Some(format!("it's {}, more than there's free memory to hold while it's saved ({} free)", size_text(size), size_text(free))),
        _ => None,
    }
}

/// What to call a download: the name the server gives it, or the last part
/// of its address; with only letters, digits and a little punctuation.
pub fn file_name(url: &Url, disposition: Option<&str>) -> String {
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

/// Creates the file a download called `name` goes in: "name", or "name
/// (2)" and so on if that's taken. Returns where, and the file.
pub fn create(name: &str) -> Result<(String, genesis::File), String> {
    let _ = genesis::make_dir(FOLDER);
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    let path = (1..100)
        .map(|n| if n == 1 { format!("{FOLDER}/{name}") } else { format!("{FOLDER}/{stem} ({n}){extension}") })
        .find(|path| genesis::File::open(path).is_err())
        .ok_or_else(|| String::from("there are too many files of that name"))?;
    let file = genesis::File::create(&path).map_err(|e| e.message().to_string())?;
    Ok((path, file))
}

pub fn size_text(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        n if n < 1 << 20 => format!("{} KB", n.div_ceil(1024)),
        n => format!("{:.1} MB", n as f32 / (1 << 20) as f32),
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum State {
    Going,
    Done,
    Failed(String),
    Stopped,
}

pub struct Download {
    pub job: JobId,
    pub url: String,
    pub name: String,
    pub path: String,
    pub received: u64,
    pub total: Option<u64>,
    pub state: State,
    /// When it started and finished (uptime, ms).
    pub started: u64,
    pub finished: Option<u64>,
}

impl Download {
    /// Bytes a second, on average so far.
    fn speed(&self) -> u64 {
        let elapsed = self.finished.unwrap_or_else(genesis::uptime_ms).saturating_sub(self.started).max(1);
        self.received * 1000 / elapsed
    }

    /// How it's going, in a few words.
    pub fn describe(&self) -> String {
        match &self.state {
            State::Going => {
                let speed = self.speed();
                match self.total {
                    Some(total) if total > 0 => {
                        let left = if speed > 0 { format!(", {} left", time_text(total.saturating_sub(self.received) / speed.max(1))) } else { String::new() };
                        format!("{} of {} ({}%), {}/s{left}", size_text(self.received), size_text(total), self.received * 100 / total, size_text(speed))
                    }
                    _ => format!("{}, {}/s", size_text(self.received), size_text(speed)),
                }
            }
            State::Done => format!("{} · saved as {}", size_text(self.received), self.path),
            State::Failed(why) => format!("Failed: {why}"),
            State::Stopped => String::from("Stopped"),
        }
    }
}

fn time_text(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        s if s < 3600 => format!("{} min", s.div_ceil(60)),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

#[derive(Default)]
pub struct Downloads {
    pub list: Vec<Download>,
    /// Something changed since the list page was drawn.
    pub changed: bool,
}

impl Downloads {
    pub fn find(&mut self, job: JobId) -> Option<&mut Download> {
        self.list.iter_mut().find(|d| d.job == job && d.state == State::Going)
    }

    pub fn going(&self) -> usize {
        self.list.iter().filter(|d| d.state == State::Going).count()
    }

    /// For the status bar, while some are going.
    pub fn summary(&self) -> Option<String> {
        let going: Vec<&Download> = self.list.iter().filter(|d| d.state == State::Going).collect();
        match going.as_slice() {
            [] => None,
            [one] => Some(format!("Downloading {}: {} (Ctrl+Shift+Y lists downloads)", one.name, one.describe())),
            more => Some(format!("{} downloads going (Ctrl+Shift+Y lists them)", more.len())),
        }
    }

    /// genesis://downloads.
    pub fn page(&self) -> String {
        let escape = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
        let mut html = String::from("<title>Downloads</title><h1>Downloads</h1>");
        if self.list.is_empty() {
            html.push_str("<p>Nothing downloaded since Browser started. Files that aren't pages (a PDF, a zip, a video) are saved in /data/Downloads as they come; open them from Files.</p>");
            return html;
        }
        html.push_str("<p>Newest first. Files are saved in /data/Downloads; open them from Files. (Genesis's files can be up to 64 MiB for now, so downloads can too.)</p><ul>");
        for (index, download) in self.list.iter().enumerate().rev() {
            html.push_str(&format!("<li><b>{}</b> <i>{}</i><br>{}", escape(&download.name), escape(&download.url), escape(&download.describe())));
            if download.state == State::Going {
                html.push_str(&format!(" (<a href=\"genesis://downloads/stop?{index}\">stop</a>)"));
            }
            html.push_str("</li>");
        }
        html.push_str("</ul><p><a href=\"genesis://downloads/clear\">Clear the list</a> (the files stay).</p>");
        html
    }

    /// Forgets those that have finished.
    pub fn clear(&mut self) {
        self.list.retain(|d| d.state == State::Going);
        self.changed = true;
    }
}
