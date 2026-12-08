//! Fetches a page over HTTPS with Genesis's TLS client, from the build
//! machine, to try the client against real servers without booting
//! Genesis:
//!
//!   cargo run -q -p genesis-tls --example get -- xkcd.com [port] [path]
//!
//! It prints the TLS version and cipher, and the response's first line.
//! (Its random numbers are only good enough for trying servers out.)

use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::exit;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use genesis_tls::Client;

/// The time now (UTC) as YYYYMMDDhhmmss.
fn now() -> u64 {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let (days, time) = ((seconds / 86400) as i64, seconds % 86400);
    // Days to a date (Howard Hinnant's civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let date = (year * 10_000 + month * 100 + day) as u64;
    date * 1_000_000 + time / 3600 * 10_000 + time / 60 % 60 * 100 + time % 60
}

fn fail(host: &str, why: impl std::fmt::Display) -> ! {
    eprintln!("{host}: {why}");
    exit(1);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(host) = args.first() else {
        eprintln!("usage: get <host> [port] [path]");
        exit(2);
    };
    let port: u16 = args.get(1).map_or(443, |p| p.parse().expect("a port number"));
    let path = args.get(2).map_or("/", String::as_str);

    // The standard library's hash keys come from the operating system's
    // random numbers.
    let mut random = [0u8; 96];
    for chunk in random.chunks_mut(8) {
        chunk.copy_from_slice(&std::collections::hash_map::RandomState::new().build_hasher().finish().to_le_bytes());
    }

    let mut stream = TcpStream::connect((host.as_str(), port)).unwrap_or_else(|e| fail(host, e));
    stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    let mut tls = Client::new(host, &random, now());
    stream.write_all(&tls.outgoing()).unwrap_or_else(|e| fail(host, e));
    let mut buffer = vec![0u8; 65536];
    while !tls.connected() {
        let read = stream.read(&mut buffer).unwrap_or_else(|e| fail(host, e));
        if read == 0 {
            fail(host, "the server hung up partway through the handshake");
        }
        tls.receive(&buffer[..read]).unwrap_or_else(|e| fail(host, e));
        stream.write_all(&tls.outgoing()).unwrap_or_else(|e| fail(host, e));
    }
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Genesis\r\nConnection: close\r\n\r\n");
    tls.send(request.as_bytes()).unwrap();
    stream.write_all(&tls.outgoing()).unwrap_or_else(|e| fail(host, e));
    let mut response = Vec::new();
    while !tls.closed() {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => tls.receive(&buffer[..read]).unwrap_or_else(|e| fail(host, e)),
        }
        response.extend_from_slice(&tls.plaintext());
    }
    let status = String::from_utf8_lossy(&response).lines().next().unwrap_or("(no response)").to_string();
    println!("{host}: {}, {}: {status} ({} bytes)", tls.version().unwrap(), tls.cipher().unwrap(), response.len());
}
