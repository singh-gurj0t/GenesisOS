//! Ogg (RFC 3533): pages, each checked against its CRC, carrying packets;
//! and Opus in Ogg (RFC 7845): OpusHead, OpusTags, then Opus packets,
//! decoded with our own decoder (`opus`).

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use crate::opus::{MAX_FRAME, MultistreamDecoder, OpusHead};
use crate::tags::Tags;

pub type Result<T> = core::result::Result<T, &'static str>;

/// Decoding from this far (in 48 kHz samples) before a place seeked to,
/// as RFC 7845 asks, so the decoder has settled by then.
const PREROLL: i64 = 3840;

/// One page's facts.
#[derive(Clone, Copy, Debug)]
struct Page {
    start: usize,
    /// Where its lacing values and its body are, and where it ends.
    lacing: usize,
    segments: usize,
    end: usize,
    /// The first packet on it carries on from the page before.
    continued: bool,
    /// Where the last packet finishing on it ends, in samples (-1: none
    /// does).
    granule: i64,
    serial: u32,
}

fn crc32(data: &[u8]) -> u32 {
    static TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = (i as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 0x8000_0000 != 0 { crc << 1 ^ 0x04C1_1DB7 } else { crc << 1 };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    data.iter().fold(0u32, |crc, &b| crc << 8 ^ TABLE[((crc >> 24) as u8 ^ b) as usize])
}

/// The page at `at`, if a whole one with the right CRC is there.
fn page_at(data: &[u8], at: usize) -> Option<Page> {
    let header = data.get(at..at + 27)?;
    if &header[..4] != b"OggS" || header[4] != 0 {
        return None;
    }
    let segments = header[26] as usize;
    let lacing = at + 27;
    let body: usize = data.get(lacing..lacing + segments)?.iter().map(|&l| l as usize).sum();
    let end = lacing + segments + body;
    let page = data.get(at..end)?;
    let mut copy = Vec::from(page);
    copy[22..26].fill(0);
    if crc32(&copy) != u32::from_le_bytes(header[22..26].try_into().unwrap()) {
        return None;
    }
    Some(Page {
        start: at,
        lacing,
        segments,
        end,
        continued: header[5] & 1 != 0,
        granule: i64::from_le_bytes(header[6..14].try_into().unwrap()),
        serial: u32::from_le_bytes(header[14..18].try_into().unwrap()),
    })
}

/// The first whole page at or after `at`.
fn page_from(data: &[u8], mut at: usize) -> Option<Page> {
    while at + 27 <= data.len() {
        if &data[at..at + 4] == b"OggS"
            && let Some(page) = page_at(data, at)
        {
            return Some(page);
        }
        at += 1;
    }
    None
}

/// Opus in an Ogg file, decoded to 48 kHz stereo.
pub struct OggOpus {
    data: Vec<u8>,
    serial: u32,
    head: OpusHead,
    pub tags: Tags,
    decoder: MultistreamDecoder,
    first_audio: usize,
    /// The next page to read, its packets waiting, and a packet begun on
    /// a page before.
    at: usize,
    waiting: VecDeque<Vec<u8>>,
    partial: Vec<u8>,
    /// After a seek: the first packet on the next page started before it.
    skip_continued: bool,
    /// Where the next decoded sample is (48 kHz, from the song's start:
    /// negative during the pre-skip).
    position: i64,
    /// Samples before this are dropped (after a seek).
    keep_from: i64,
    /// The song's length in samples, from the last page.
    pub total: Option<u64>,
    pcm: Vec<i16>,
}

impl OggOpus {
    pub fn open(data: Vec<u8>) -> Result<OggOpus> {
        let first = page_at(&data, 0).ok_or("not an Ogg file")?;
        let serial = first.serial;
        let mut reader = Packets { at: 0, serial, waiting: VecDeque::new(), partial: Vec::new() };
        let head_packet = reader.next(&data).ok_or("its first packet is missing")?;
        if head_packet.starts_with(b"\x01vorbis") {
            return Err("Ogg Vorbis isn't one Genesis plays yet");
        }
        let head = OpusHead::parse(&head_packet).map_err(|_| "it isn't Opus")?;
        let tags_packet = reader.next(&data).ok_or("its OpusTags are missing")?;
        let tags = if tags_packet.starts_with(b"OpusTags") { Tags::from_vorbis_comment(&tags_packet[8..]) } else { Tags::default() };
        // Audio starts on a fresh page after the headers.
        let first_audio = reader.at;
        let decoder = MultistreamDecoder::new(&head, 2)?;
        // The length: the last page's granule, less the pre-skip.
        let mut total = None;
        let mut at = data.len().saturating_sub(65_536);
        while let Some(page) = page_from(&data, at) {
            if page.serial == serial && page.granule >= 0 {
                total = Some((page.granule - head.pre_skip as i64).max(0) as u64);
            }
            at = page.end;
        }
        let position = -(head.pre_skip as i64);
        Ok(OggOpus {
            data,
            serial,
            head,
            tags,
            decoder,
            first_audio,
            at: first_audio,
            waiting: VecDeque::new(),
            partial: Vec::new(),
            skip_continued: false,
            position,
            keep_from: 0,
            total,
            pcm: vec![0; MAX_FRAME * 2],
        })
    }

    pub fn channels(&self) -> usize {
        self.head.channels
    }

    fn next_packet(&mut self) -> Option<Vec<u8>> {
        let mut reader = Packets { at: self.at, serial: self.serial, waiting: core::mem::take(&mut self.waiting), partial: core::mem::take(&mut self.partial) };
        if self.skip_continued {
            self.skip_continued = false;
            reader.skip_continued(&self.data);
        }
        let packet = reader.next(&self.data);
        (self.at, self.waiting, self.partial) = (reader.at, reader.waiting, reader.partial);
        packet
    }

    /// Decodes on: appends 48 kHz stereo to `out`. False at the end.
    pub fn read(&mut self, out: &mut Vec<i16>) -> bool {
        loop {
            let Some(packet) = self.next_packet() else { return false };
            let n = match self.decoder.decode(Some(&packet), &mut self.pcm) {
                Ok(n) => n,
                Err(_) => self.decoder.decode(None, &mut self.pcm).unwrap_or(0),
            };
            let start = self.position;
            self.position += n as i64;
            // Keep what's after the pre-skip (and a seek's preroll), and
            // before the end the last page gives.
            let from = (self.keep_from.max(0) - start).clamp(0, n as i64) as usize;
            let to = match self.total {
                Some(total) => (total as i64 - start).clamp(0, n as i64) as usize,
                None => n,
            };
            if from < to {
                out.extend_from_slice(&self.pcm[from * 2..to * 2]);
                return true;
            }
            if self.total.is_some_and(|total| start >= total as i64) {
                return false;
            }
        }
    }

    /// Goes to sample `target` (48 kHz): decoding starts a little before.
    pub fn seek(&mut self, target: u64) {
        let pre_skip = self.head.pre_skip as i64;
        let want = (target as i64 - PREROLL).max(0) + pre_skip;
        // The last page ending before `want`: halving, then page by page.
        let (mut low, mut high) = (self.first_audio, self.data.len());
        let mut best: Option<Page> = None;
        while high - low > 8192 {
            let middle = low + (high - low) / 2;
            match page_from(&self.data, middle) {
                Some(page) if page.start < high && page.serial == self.serial && page.granule >= 0 && page.granule <= want => {
                    best = Some(page);
                    low = page.start;
                }
                Some(page) if page.start < high && (page.serial != self.serial || page.granule < 0) => low = page.end.min(high),
                _ => high = middle,
            }
        }
        let mut at = best.map_or(self.first_audio, |p| p.end);
        while let Some(page) = page_from(&self.data, at) {
            if page.serial == self.serial && page.granule >= 0 {
                if page.granule > want {
                    break;
                }
                best = Some(page);
            }
            at = page.end;
        }
        self.decoder.reset();
        self.waiting.clear();
        self.partial.clear();
        match best {
            Some(page) => {
                (self.at, self.position, self.skip_continued) = (page.end, page.granule - pre_skip, true);
            }
            None => {
                (self.at, self.position, self.skip_continued) = (self.first_audio, -pre_skip, false);
            }
        }
        self.keep_from = target as i64;
    }
}

/// Packets out of the pages of one stream.
struct Packets {
    at: usize,
    serial: u32,
    waiting: VecDeque<Vec<u8>>,
    partial: Vec<u8>,
}

impl Packets {
    fn next(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        loop {
            if let Some(packet) = self.waiting.pop_front() {
                return Some(packet);
            }
            let page = page_from(data, self.at)?;
            self.at = page.end;
            if page.serial != self.serial {
                continue;
            }
            let mut body = page.lacing + page.segments;
            for &l in &data[page.lacing..page.lacing + page.segments] {
                self.partial.extend_from_slice(&data[body..body + l as usize]);
                body += l as usize;
                if l < 255 {
                    self.waiting.push_back(core::mem::take(&mut self.partial));
                }
            }
        }
    }

    /// Drops the end of a packet that began before the next page.
    fn skip_continued(&mut self, data: &[u8]) {
        let Some(page) = page_from(data, self.at) else { return };
        if !page.continued || page.serial != self.serial {
            return;
        }
        self.at = page.end;
        let lacing = &data[page.lacing..page.lacing + page.segments];
        let mut body = page.lacing + page.segments;
        let mut i = 0;
        // The continued packet's segments, up to its last (< 255).
        while i < lacing.len() {
            body += lacing[i] as usize;
            i += 1;
            if lacing[i - 1] < 255 {
                break;
            }
        }
        if i == lacing.len() && lacing.last().is_some_and(|&l| l == 255) {
            return; // it carries on onto the next page too: rare; ignore
        }
        for &l in &lacing[i..] {
            self.partial.extend_from_slice(&data[body..body + l as usize]);
            body += l as usize;
            if l < 255 {
                self.waiting.push_back(core::mem::take(&mut self.partial));
            }
        }
    }
}
