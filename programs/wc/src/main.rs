//! Counts the lines, words and bytes in a file, like Unix's `wc`.
//! Usage: `wc notes.txt`, or `... | run wc` for what's piped in.

#![no_std]
#![no_main]

use genesis::{File, println};

genesis::entry!(main);

fn main() {
    let path = genesis::args();
    // With no file, what's piped in (`... | run wc`).
    let piped = path.is_empty() && genesis::input_is_piped();
    if path.is_empty() && !piped {
        println!("usage: wc <file>, or ... | run wc");
        genesis::exit(1);
    }
    let mut file = (!piped).then(|| {
        File::open(path).unwrap_or_else(|problem| {
            println!("wc: can't open {path}: {problem}");
            genesis::exit(1)
        })
    });

    let (mut lines, mut words, mut bytes) = (0, 0, 0);
    let mut in_word = false;
    let mut buffer = [0; 512];
    loop {
        let count = match &mut file {
            Some(file) => file.read(&mut buffer).unwrap_or_else(|problem| {
                println!("wc: can't read {path}: {problem}");
                genesis::exit(1)
            }),
            None => genesis::read_input(&mut buffer),
        };
        if count == 0 {
            break;
        }
        for &byte in &buffer[..count] {
            bytes += 1;
            if byte == b'\n' {
                lines += 1;
            }
            if byte.is_ascii_whitespace() {
                in_word = false;
            } else if !in_word {
                in_word = true;
                words += 1;
            }
        }
    }
    let source = if piped { "what was piped in" } else { path };
    println!("{lines} lines, {words} words, {bytes} bytes in {source}");
}
