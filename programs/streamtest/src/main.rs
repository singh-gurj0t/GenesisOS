//! Checks streaming downloads (`genesis::net::Stream`) against a file on a
//! web server: the whole file read a piece at a time, then in ranges one
//! after another (on one kept-open connection), a HEAD, a range past the
//! end, and two ranges at once on two threads; every byte compared.
//!
//! `streamtest <url> [local]`. With `local`, the server is
//! `tests/stream-server.py`, and its chunked and slow versions of the file
//! are checked too (the chunk decoder, and reads that time out). Ends with
//! `streamtest: PASS` or `streamtest: FAIL`, and the file's FNV-1a hash.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use genesis::net::Stream;
use genesis::{println, thread};

genesis::entry!(main);

/// The size of each range asked for.
const RANGE: u64 = 1 << 20;

fn main() {
    let mut words = genesis::args().split_whitespace();
    let Some(url) = words.next() else {
        println!("usage: streamtest <url> [local]");
        genesis::exit(2);
    };
    let local = words.next() == Some("local");
    let mut problems = Vec::new();
    match run(url, local, &mut problems) {
        Ok(hash) if problems.is_empty() => println!("streamtest: PASS (FNV-1a {hash:016x})"),
        Ok(_) => fail(&problems),
        Err(why) => {
            problems.push(why);
            fail(&problems);
        }
    }
}

fn fail(problems: &[String]) -> ! {
    for problem in problems.iter().take(20) {
        println!("streamtest: {problem}");
    }
    println!("streamtest: FAIL: {} problems", problems.len());
    genesis::exit(1);
}

/// FNV-1a, 64 bits: to compare with the file's on the build machine.
fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01B3))
}

fn mb_per_second(bytes: usize, ms: u64) -> String {
    let rate = bytes as u64 * 1000 / ms.max(1);
    format!("{}.{} MB/s", rate / 1_000_000, rate % 1_000_000 / 100_000)
}

/// Reads all of a stream's body, in pieces of `piece` bytes.
fn read_all(stream: &mut Stream, piece: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut buffer = vec![0u8; piece];
    loop {
        let count = stream.read(&mut buffer).map_err(|e| format!("reading failed: {e}"))?;
        if count == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&buffer[..count]);
    }
}

fn run(url: &str, local: bool, problems: &mut Vec<String>) -> Result<u64, String> {
    // The whole file, 64 KiB at a time.
    let started = genesis::uptime_ms();
    let mut stream = Stream::open(url, &[]).map_err(|e| format!("couldn't open {url}: {e}"))?;
    if stream.status() != 200 {
        return Err(format!("{url} answered {}", stream.status()));
    }
    let whole = read_all(&mut stream, 64 * 1024)?;
    drop(stream);
    let took = genesis::uptime_ms() - started;
    let size = whole.len() as u64;
    let hash = fnv(&whole);
    println!("streamtest: whole file: {size} bytes in {took} ms ({}), FNV-1a {hash:016x}", mb_per_second(whole.len(), took));
    if size == 0 {
        return Err(String::from("the file is empty"));
    }

    // Range after range, on the connection kept open from the last.
    let started = genesis::uptime_ms();
    let mut at = 0;
    let mut ranges = 0;
    while at < size {
        let end = (at + RANGE).min(size) - 1;
        let mut stream = Stream::range(url, at, Some(end)).map_err(|e| format!("couldn't open bytes {at}-{end}: {e}"))?;
        if stream.status() != 206 || stream.total_length() != Some(size) || stream.length() != Some(end - at + 1) {
            problems.push(format!("bytes {at}-{end}: status {}, {:?} of {:?}", stream.status(), stream.length(), stream.total_length()));
        }
        // Odd-sized reads, to cross every boundary.
        let body = read_all(&mut stream, 40_000)?;
        if body != whole[at as usize..=end as usize] {
            problems.push(format!("bytes {at}-{end} differ from the whole file's ({} bytes came)", body.len()));
        }
        at = end + 1;
        ranges += 1;
    }
    let took = genesis::uptime_ms() - started;
    println!("streamtest: {ranges} ranges of {} KiB one after another in {took} ms ({}): {}", RANGE / 1024, mb_per_second(whole.len(), took), verdict(problems));

    // A range from the middle to the end, read with a timeout.
    let middle = size / 2;
    let mut stream = Stream::range(url, middle, None).map_err(|e| format!("couldn't open the second half: {e}"))?;
    let mut tail = Vec::new();
    let mut buffer = vec![0u8; 100_000];
    while let Some(count) = stream.read_timeout(&mut buffer, 5000).map_err(|e| format!("reading the second half failed: {e}"))? {
        if count == 0 {
            break;
        }
        tail.extend_from_slice(&buffer[..count]);
    }
    if whole.get(middle as usize..) != Some(tail.as_slice()) {
        problems.push(format!("the second half (from {middle}) differs ({} bytes came)", tail.len()));
    }

    // A HEAD: the headers only.
    let mut head = Stream::request(url, "HEAD", &[], None, None).map_err(|e| format!("HEAD failed: {e}"))?;
    if head.status() != 200 || head.length() != Some(size) || head.read(&mut buffer).ok() != Some(0) {
        problems.push(format!("HEAD: status {}, length {:?}", head.status(), head.length()));
    }
    drop(head);

    // Past the end.
    let beyond = Stream::range(url, size + 10, None).map_err(|e| format!("a range past the end failed: {e}"))?;
    if beyond.status() != 416 {
        problems.push(format!("a range past the end answered {}, not 416", beyond.status()));
    }
    drop(beyond);

    // Two ranges at once, on two threads (two connections).
    let halves: Vec<_> = [(0, middle - 1), (middle, size - 1)]
        .into_iter()
        .map(|(start, end)| {
            let url = String::from(url);
            thread::spawn(move || -> Result<(u64, Vec<u8>), String> {
                let mut stream = Stream::range(&url, start, Some(end)).map_err(|e| format!("couldn't open bytes {start}-{end}: {e}"))?;
                Ok((start, read_all(&mut stream, 64 * 1024)?))
            })
        })
        .collect();
    for half in halves {
        let (start, body) = half.join()?;
        if whole.get(start as usize..start as usize + body.len()) != Some(body.as_slice()) || body.is_empty() {
            problems.push(format!("the range from {start}, read on its own thread, differs"));
        }
    }
    println!("streamtest: second half with timeouts, HEAD, past the end (416), two threads at once: {}", verdict(problems));

    if local {
        local_only(url, &whole, problems)?;
    }
    Ok(hash)
}

/// What `tests/stream-server.py` also serves: the file in chunks, and the
/// start of it slowly.
fn local_only(url: &str, whole: &[u8], problems: &mut Vec<String>) -> Result<(), String> {
    let (base, name) = url.rsplit_once('/').ok_or("the address has no file name")?;
    let mut chunked = Stream::open(&format!("{base}/chunked/{name}"), &[]).map_err(|e| format!("couldn't open the chunked file: {e}"))?;
    let body = read_all(&mut chunked, 50_000)?;
    if chunked.header("transfer-encoding") != Some("chunked") || body != whole {
        problems.push(format!("the chunked file differs ({} of {} bytes)", body.len(), whole.len()));
    }
    drop(chunked);

    // 16 KiB every 100 ms: reads that wait 10 ms at most come back empty
    // often.
    let mut slow = Stream::open(&format!("{base}/slow/{name}"), &[]).map_err(|e| format!("couldn't open the slow file: {e}"))?;
    let (mut body, mut empty) = (Vec::new(), 0);
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match slow.read_timeout(&mut buffer, 10).map_err(|e| format!("reading the slow file failed: {e}"))? {
            None => empty += 1,
            Some(0) => break,
            Some(count) => body.extend_from_slice(&buffer[..count]),
        }
    }
    let wanted = &whole[..whole.len().min(256 * 1024)];
    if body != wanted || empty == 0 {
        problems.push(format!("the slow file: {} of {} bytes, {empty} reads that timed out", body.len(), wanted.len()));
    }
    println!("streamtest: chunked file ({} bytes), slow file ({empty} reads timed out while waiting): {}", whole.len(), verdict(problems));
    Ok(())
}

fn verdict(problems: &[String]) -> &'static str {
    if problems.is_empty() { "all bytes match" } else { "PROBLEMS" }
}
