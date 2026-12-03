//! Draws a folder and everything inside it as a tree, like Unix's `tree`.
//! Usage: `tree` (the current folder) or `tree /boot`

#![no_std]
#![no_main]

use genesis::{print, println};

genesis::entry!(main);

const MAX_DEPTH: usize = 16;

/// A path that grows and shrinks as `walk` goes in and out of folders.
struct Path {
    bytes: [u8; 256],
    len: usize,
}

impl Path {
    fn new(start: &str) -> Path {
        let mut path = Path { bytes: [0; 256], len: 0 };
        path.push_str(start);
        path
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    fn push_str(&mut self, text: &str) -> bool {
        let end = self.len + text.len();
        if end > self.bytes.len() {
            return false;
        }
        self.bytes[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
        true
    }

    /// Adds a name to the path. Returns false if the path would be too long.
    fn push(&mut self, name: &str) -> bool {
        let before = self.len;
        let separator_ok = self.as_str().ends_with('/') || self.push_str("/");
        if separator_ok && self.push_str(name) {
            return true;
        }
        self.len = before;
        false
    }

    /// Removes the last name.
    fn pop(&mut self) {
        if let Some(slash) = self.as_str().rfind('/') {
            self.len = slash.max(1);
        }
    }
}

struct Totals {
    folders: u32,
    files: u32,
}

fn main() {
    let start = match genesis::args() {
        "" => ".",
        path => path,
    };
    println!("{start}");
    let mut totals = Totals { folders: 0, files: 0 };
    walk(&mut Path::new(start), 0, 0, &mut totals);
    println!("\n{} folders, {} files", totals.folders, totals.files);
}

/// Prints the folder at `path`, `depth` levels down. Bit n of `open_levels`
/// says the folder at depth n has more entries below this one, so its line
/// continues down the left.
fn walk(path: &mut Path, depth: usize, open_levels: u32, totals: &mut Totals) {
    let mut buffer = [0; 2048];
    let entries = match genesis::list(path.as_str(), &mut buffer) {
        Ok(entries) => entries,
        Err(problem) => {
            println!("(can't list {}: {problem})", path.as_str());
            return;
        }
    };
    let mut entries = entries.peekable();
    while let Some(entry) = entries.next() {
        let last = entries.peek().is_none();
        for level in 0..depth {
            print!("{}", if open_levels & (1 << level) != 0 { "|   " } else { "    " });
        }
        print!("{}", if last { "`-- " } else { "|-- " });
        if entry.is_dir {
            println!("{}/", entry.name);
            totals.folders += 1;
            if depth < MAX_DEPTH && path.push(entry.name) {
                let open = if last { open_levels } else { open_levels | 1 << depth };
                walk(path, depth + 1, open, totals);
                path.pop();
            }
        } else {
            println!("{} ({} bytes)", entry.name, entry.size);
            totals.files += 1;
        }
    }
}
