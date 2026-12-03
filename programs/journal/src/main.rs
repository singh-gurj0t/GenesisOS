//! A diary that lives on disk. `journal Bought milk` adds an entry to
//! journal.txt in the current folder; plain `journal` shows them all.

#![no_std]
#![no_main]

use core::fmt::Write;

use genesis::{File, print, println};

genesis::entry!(main);

const JOURNAL: &str = "journal.txt";

fn main() {
    let entry = genesis::args();
    if !entry.is_empty() {
        let number = count_entries() + 1;
        let mut file = File::append(JOURNAL).unwrap_or_else(|problem| fail(problem));
        if writeln!(file, "{number}. {entry}").is_err() {
            fail("couldn't write the entry");
        }
        // Closing saves the file; report it if that goes wrong.
        file.close().unwrap_or_else(|problem| fail(problem));
        println!("Added entry {number}.");
    }
    show_journal();
}

fn fail(problem: impl core::fmt::Display) -> ! {
    println!("journal: {problem}");
    genesis::exit(1)
}

/// One entry per line, so count the lines.
fn count_entries() -> usize {
    let Ok(mut file) = File::open(JOURNAL) else {
        return 0;
    };
    let mut buffer = [0; 512];
    let mut lines = 0;
    while let Ok(count) = file.read(&mut buffer)
        && count > 0
    {
        lines += buffer[..count].iter().filter(|&&b| b == b'\n').count();
    }
    lines
}

fn show_journal() {
    let Ok(mut file) = File::open(JOURNAL) else {
        println!("The journal is empty. Add an entry with: journal <text>");
        return;
    };
    println!("--- {JOURNAL} ---");
    let mut buffer = [0; 512];
    while let Ok(count) = file.read(&mut buffer)
        && count > 0
    {
        for chunk in buffer[..count].utf8_chunks() {
            print!("{}", chunk.valid());
        }
    }
}
