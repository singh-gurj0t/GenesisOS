//! DNS: looking up a name's address by asking the name server DHCP gave
//! us, over UDP.

use alloc::vec::Vec;

use super::{Ip, wait_for, wait_for_address, with};

/// The address of `name`.
pub fn lookup(name: &str) -> Result<Ip, &'static str> {
    let config = wait_for_address(4000).ok_or("there's no network connection (no address from DHCP)")?;
    let id = crate::random::secure_u64() as u16;
    let query = question(id, name)?;
    // (Only the name server's answer can get in on this port.)
    let port = with(|net| net.open_udp((config.dns, 53))).ok_or("there's no network card")?;
    let mut result = Err("the name server didn't answer");
    'tries: for _ in 0..3 {
        with(|net| net.send_udp(config.dns, port, 53, &query));
        // Anything that isn't the answer to this question (a forgery, say)
        // is ignored, and we keep waiting for the real one.
        let until = crate::interrupts::ticks() + 1500 * crate::interrupts::TIMER_HZ / 1000;
        while crate::interrupts::ticks() < until {
            let left = (until - crate::interrupts::ticks()) * 1000 / crate::interrupts::TIMER_HZ;
            let Some((_, _, reply)) = wait_for(left.max(1), |net| net.take_udp(port)) else { break };
            if let Some(found) = answer(&reply, id) {
                result = found;
                break 'tries;
            }
        }
    }
    with(|net| net.close_udp(port));
    result
}

fn question(id: u16, name: &str) -> Result<Vec<u8>, &'static str> {
    let name = name.trim_end_matches('.');
    if name.is_empty() || name.len() > 253 {
        return Err("that isn't a valid name");
    }
    let mut packet = Vec::with_capacity(18 + name.len());
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion wanted; one question
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("that isn't a valid name");
        }
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.extend_from_slice(&[0, 0, 1, 0, 1]); // end; type A; class IN
    Ok(packet)
}

fn skip_name(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let length = *data.get(at)?;
        match length {
            0 => return Some(at + 1),
            l if l & 0xC0 == 0xC0 => return Some(at + 2), // a pointer to a name earlier on
            l => at += 1 + l as usize,
        }
    }
}

/// The address in `reply`, or why there isn't one; `None` if it isn't an
/// answer to our question `id` at all.
fn answer(reply: &[u8], id: u16) -> Option<Result<Ip, &'static str>> {
    // Ours: our identifier, and marked as an answer.
    if reply.len() < 12 || reply[..2] != id.to_be_bytes() || reply[2] & 0x80 == 0 {
        return None;
    }
    Some(read_answer(reply))
}

fn read_answer(reply: &[u8]) -> Result<Ip, &'static str> {
    if reply[3] & 0xF == 3 {
        return Err("there's no such name");
    }
    let questions = u16::from_be_bytes([reply[4], reply[5]]);
    let answers = u16::from_be_bytes([reply[6], reply[7]]);
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(reply, at).ok_or("the name server's answer was cut short")? + 4;
    }
    for _ in 0..answers {
        at = skip_name(reply, at).ok_or("the name server's answer was cut short")?;
        let record = reply.get(at..at + 10).ok_or("the name server's answer was cut short")?;
        let (kind, length) = (u16::from_be_bytes([record[0], record[1]]), u16::from_be_bytes([record[8], record[9]]) as usize);
        at += 10;
        if kind == 1 && length == 4 {
            return reply.get(at..at + 4).and_then(|ip| ip.try_into().ok()).ok_or("the name server's answer was cut short");
        }
        at += length; // something else, such as an alias (CNAME): look on
    }
    Err("that name has no address")
}