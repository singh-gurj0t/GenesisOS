//! What Browser keeps between runs: bookmarks, the pages visited, and the
//! cookies sites set that are meant to last. They live on the GENESIS
//! drive in `/data/Browser` (bookmarks and history one page a line: its
//! address, a tab, its title), so they're encrypted with the rest of the
//! user's files when that's on. Without a drive to keep them on, they last
//! until Browser closes.
//!
//! The history file is only added to (a line per visit); reading it keeps
//! each address's latest visit, and it's written out afresh once it holds
//! far more lines than that.

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use genesis::File;
use genesis_web::cookies::{self, Context, Jar};
use genesis_web::http::Response;
use genesis_web::url::Url;

const FOLDER: &str = "/data/Browser";
const BOOKMARKS: &str = "/data/Browser/bookmarks.txt";
const HISTORY: &str = "/data/Browser/history.txt";
const COOKIES: &str = "/data/Browser/cookies.txt";
/// The most pages remembered.
const MAX_HISTORY: usize = 1000;
/// The most suggestions under the address bar.
pub const MAX_SUGGESTIONS: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub url: String,
    pub title: String,
}

pub struct Saved {
    pub bookmarks: Vec<Entry>,
    /// Newest first, each address once.
    pub history: Vec<Entry>,
    /// Shared with pages' scripts (`document.cookie`, and their requests).
    pub jar: Rc<RefCell<Jar>>,
}

/// One line per entry: address, tab, title (with any tabs or line breaks
/// in the title made spaces).
fn line(entry: &Entry) -> String {
    let title: String = entry.title.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect();
    alloc::format!("{}\t{}\n", entry.url, title.trim())
}

fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|line| {
            let (url, title) = line.split_once('\t').unwrap_or((line, ""));
            let url = url.trim();
            (!url.is_empty()).then(|| Entry { url: url.to_string(), title: title.trim().to_string() })
        })
        .collect()
}

/// The latest visit to each address, newest first, from the history file's
/// lines (oldest first).
fn latest(visits: Vec<Entry>) -> Vec<Entry> {
    let mut seen = Vec::new();
    for visit in visits.into_iter().rev() {
        if seen.len() < MAX_HISTORY && !seen.iter().any(|e: &Entry| e.url == visit.url) {
            seen.push(visit);
        }
    }
    seen
}

fn read(path: &str) -> Vec<Entry> {
    genesis::read_file(path).map(|bytes| parse(&String::from_utf8_lossy(&bytes))).unwrap_or_default()
}

fn write(path: &str, entries: &[Entry]) {
    let _ = genesis::make_dir(FOLDER);
    if let Ok(mut file) = File::create(path) {
        let text: String = entries.iter().map(line).collect();
        let _ = file.write_bytes(text.as_bytes());
        let _ = file.close();
    }
}

/// Whether every word typed is in `entry`'s address or title.
fn matches(entry: &Entry, words: &[String]) -> bool {
    let url = entry.url.to_ascii_lowercase();
    let title = entry.title.to_ascii_lowercase();
    words.iter().all(|word| url.contains(word.as_str()) || title.contains(word.as_str()))
}

impl Saved {
    pub fn load() -> Saved {
        let visits = read(HISTORY);
        let lines = visits.len();
        let history = latest(visits);
        // Mostly repeat visits: write just the latest of each.
        if lines > 2 * MAX_HISTORY {
            let oldest_first: Vec<Entry> = history.iter().rev().cloned().collect();
            write(HISTORY, &oldest_first);
        }
        let mut jar = genesis::read_file(COOKIES).map(|bytes| Jar::from_text(&String::from_utf8_lossy(&bytes))).unwrap_or_default();
        jar.forget_expired(genesis::clock());
        Saved { bookmarks: read(BOOKMARKS), history, jar: Rc::new(RefCell::new(jar)) }
    }

    /// The cookies to send with a request to `url`.
    pub fn cookie_header(&self, url: &Url, context: Context) -> Option<String> {
        self.jar.borrow().header(url, genesis::clock(), context)
    }

    /// Keeps the cookies a response to `url` sets (saving those meant to
    /// last).
    pub fn take_cookies(&mut self, url: &Url, response: &Response) {
        let now = genesis::clock();
        let server_date = response.header("date").and_then(cookies::parse_date);
        let mut lasting = false;
        for (name, value) in &response.headers {
            if name == "set-cookie" {
                lasting |= self.jar.borrow_mut().store(url, value, now, server_date);
            }
        }
        if lasting {
            self.save_cookies();
        }
    }

    pub fn remove_cookies(&mut self, site: &str) {
        if self.jar.borrow_mut().remove_site(site) {
            self.save_cookies();
        }
    }

    pub fn clear_cookies(&mut self) {
        self.jar.borrow_mut().clear();
        self.save_cookies();
    }

    fn save_cookies(&self) {
        save_jar(&self.jar.borrow());
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    /// Bookmarks `url`, or takes the bookmark away if it had one. Returns
    /// whether it's bookmarked now.
    pub fn toggle_bookmark(&mut self, url: &str, title: &str) -> bool {
        let had = self.is_bookmarked(url);
        if had {
            self.bookmarks.retain(|b| b.url != url);
        } else {
            self.bookmarks.push(Entry { url: url.to_string(), title: title.to_string() });
        }
        write(BOOKMARKS, &self.bookmarks);
        !had
    }

    pub fn remove_bookmark(&mut self, url: &str) {
        self.bookmarks.retain(|b| b.url != url);
        write(BOOKMARKS, &self.bookmarks);
    }

    /// Notes a visit to `url`.
    pub fn visited(&mut self, url: &str, title: &str) {
        let entry = Entry { url: url.to_string(), title: title.to_string() };
        self.history.retain(|e| e.url != url);
        self.history.insert(0, entry.clone());
        self.history.truncate(MAX_HISTORY);
        let _ = genesis::make_dir(FOLDER);
        if let Ok(mut file) = File::append(HISTORY) {
            let _ = file.write_bytes(line(&entry).as_bytes());
            let _ = file.close();
        }
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        let _ = genesis::delete(HISTORY);
    }

    /// Bookmarks, then pages visited, whose address or title has every
    /// word of `typed` in it.
    pub fn suggestions(&self, typed: &str) -> Vec<Entry> {
        let words: Vec<String> = typed.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<Entry> = Vec::new();
        for entry in self.bookmarks.iter().chain(&self.history) {
            if found.len() == MAX_SUGGESTIONS {
                break;
            }
            if matches(entry, &words) && !found.iter().any(|f| f.url == entry.url) {
                found.push(entry.clone());
            }
        }
        found
    }
}

/// Saves the cookies meant to last (in /data/Browser); with none, the file
/// goes.
pub fn save_jar(jar: &Jar) {
    let text = jar.to_text(genesis::clock());
    if text.is_empty() {
        let _ = genesis::delete(COOKIES);
        return;
    }
    let _ = genesis::make_dir(FOLDER);
    if let Ok(mut file) = File::create(COOKIES) {
        let _ = file.write_bytes(text.as_bytes());
        let _ = file.close();
    }
}
