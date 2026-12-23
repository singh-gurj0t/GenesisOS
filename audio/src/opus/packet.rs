//! Opus packets (RFC 6716 section 3): the table-of-contents byte and the
//! four ways of putting 1 to 48 frames in a packet.

/// Which codec a frame uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Silk,
    Hybrid,
    Celt,
}

/// Audio bandwidth, from narrowband (4 kHz) to fullband (20 kHz).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Bandwidth {
    Narrow,
    Medium,
    Wide,
    SuperWide,
    Full,
}

pub struct Toc {
    pub mode: Mode,
    pub bandwidth: Bandwidth,
    /// Samples per frame at 48 kHz.
    pub frame_size: usize,
    pub stereo: bool,
}

pub fn toc(b: u8) -> Toc {
    let (mode, bandwidth, frame_size);
    if b & 0x80 != 0 {
        mode = Mode::Celt;
        bandwidth = match (b >> 5) & 3 {
            0 => Bandwidth::Narrow,
            1 => Bandwidth::Wide,
            2 => Bandwidth::SuperWide,
            _ => Bandwidth::Full,
        };
        frame_size = (48000 << ((b >> 3) & 3)) / 400;
    } else if b & 0x60 == 0x60 {
        mode = Mode::Hybrid;
        bandwidth = if b & 0x10 != 0 { Bandwidth::Full } else { Bandwidth::SuperWide };
        frame_size = if b & 0x08 != 0 { 960 } else { 480 };
    } else {
        mode = Mode::Silk;
        bandwidth = match (b >> 5) & 3 {
            0 => Bandwidth::Narrow,
            1 => Bandwidth::Medium,
            _ => Bandwidth::Wide,
        };
        frame_size = match (b >> 3) & 3 {
            3 => 2880,
            k => (48000 << k) / 100,
        };
    }
    Toc { mode, bandwidth, frame_size, stereo: b & 4 != 0 }
}

/// A packet split into frames: the TOC byte, and where each frame is.
pub struct Frames {
    pub toc: u8,
    pub count: usize,
    pub offsets: [usize; 48],
    pub sizes: [usize; 48],
    /// The packet's whole length including padding (for self-delimited
    /// packets inside multistream ones).
    pub packet_len: usize,
}

fn parse_size(data: &[u8]) -> Option<(usize, usize)> {
    match data.first()? {
        &b if b < 252 => Some((b as usize, 1)),
        &b => Some((4 * *data.get(1)? as usize + b as usize, 2)),
    }
}

/// Splits a packet into its frames (`opus_packet_parse_impl`).
/// `self_delimited` packets carry the last frame's length too.
pub fn parse(packet: &[u8], self_delimited: bool) -> Option<Frames> {
    let mut f = Frames { toc: *packet.first()?, count: 0, offsets: [0; 48], sizes: [0; 48], packet_len: 0 };
    let framesize = toc(f.toc).frame_size;
    let mut pos = 1usize;
    let mut len = packet.len() as isize - 1;
    let mut last_size = len;
    let mut cbr = false;
    let mut pad = 0isize;
    let count;
    match f.toc & 3 {
        0 => count = 1,
        1 => {
            count = 2;
            cbr = true;
            if !self_delimited {
                if len & 1 != 0 {
                    return None;
                }
                last_size = len / 2;
                f.sizes[0] = last_size as usize;
            }
        }
        2 => {
            count = 2;
            let (size, bytes) = parse_size(&packet[pos..])?;
            len -= bytes as isize;
            if size as isize > len {
                return None;
            }
            f.sizes[0] = size;
            pos += bytes;
            last_size = len - size as isize;
        }
        _ => {
            if len < 1 {
                return None;
            }
            let ch = packet[pos];
            pos += 1;
            count = (ch & 0x3f) as usize;
            if count == 0 || framesize * count > 5760 {
                return None;
            }
            len -= 1;
            if ch & 0x40 != 0 {
                loop {
                    if len <= 0 {
                        return None;
                    }
                    let p = packet[pos] as isize;
                    pos += 1;
                    len -= 1;
                    let tmp = if p == 255 { 254 } else { p };
                    len -= tmp;
                    pad += tmp;
                    if p != 255 {
                        break;
                    }
                }
            }
            if len < 0 {
                return None;
            }
            cbr = ch & 0x80 == 0;
            if !cbr {
                last_size = len;
                for i in 0..count - 1 {
                    let (size, bytes) = parse_size(&packet[pos..])?;
                    len -= bytes as isize;
                    if size as isize > len {
                        return None;
                    }
                    f.sizes[i] = size;
                    pos += bytes;
                    last_size -= bytes as isize + size as isize;
                }
                if last_size < 0 {
                    return None;
                }
            } else if !self_delimited {
                last_size = len / count as isize;
                if last_size * count as isize != len {
                    return None;
                }
                for i in 0..count - 1 {
                    f.sizes[i] = last_size as usize;
                }
            }
        }
    }
    if self_delimited {
        let (size, bytes) = parse_size(packet.get(pos..)?)?;
        len -= bytes as isize;
        if size as isize > len {
            return None;
        }
        pos += bytes;
        f.sizes[count - 1] = size;
        if cbr {
            if (size * count) as isize > len {
                return None;
            }
            for i in 0..count - 1 {
                f.sizes[i] = size;
            }
        } else if bytes as isize + size as isize > last_size {
            return None;
        }
    } else {
        if last_size > 1275 {
            return None;
        }
        f.sizes[count - 1] = last_size as usize;
    }
    for i in 0..count {
        f.offsets[i] = pos;
        pos += f.sizes[i];
    }
    if pos > packet.len() {
        return None;
    }
    f.count = count;
    f.packet_len = (pad + pos as isize) as usize;
    Some(f)
}
