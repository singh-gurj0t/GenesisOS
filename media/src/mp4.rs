//! The ISO BMFF (fragmented MP4) byte stream format for Media Source
//! Extensions: an initialization segment is `ftyp` and `moov` (with no
//! samples of its own: `mvex` says the movie comes in fragments); a media
//! segment is a `moof` and the `mdat` its samples are in. Read
//! incrementally: once a `moof` is whole, its samples are handed out as
//! their bytes arrive in the `mdat`. `styp`, `sidx`, `emsg`, `prft`, `free`
//! and the like are skipped.
//!
//! Sample entries understood: `vp09` (with `vpcC`), `av01` (with `av1C`)
//! and `Opus` (with `dOps`, turned into an OpusHead for the decoder).
//! Others (`avc1`, `mp4a`, ...) are read so the SourceBuffer can say what
//! they are, and refuse them; encrypted ones (`encv`, `enca`) too.
//!
//! Times: a sample's decode time is the fragment's `tfdt` plus the
//! durations before it; its presentation time adds the composition offset;
//! both less the edit list's start (`elst`'s media_time, Opus's pre-skip),
//! converted from the track's timescale exactly at each boundary so there's
//! no drift.

use crate::codecs::{Codec, Container};
use crate::parser::{ops_to_opushead, InitSegment, Item, Output, ParseResult, ParsedFrame, TrackInfo, TrackKind};
use crate::time::Time;
use alloc::string::String;
use alloc::vec::Vec;

/// The largest box read whole (`moov`, `moof`): more is damage.
const MAX_BOX: u64 = 64 << 20;

#[derive(Clone)]
struct MovieTrack {
    info: TrackInfo,
    timescale: u32,
    /// The edit list's start, in the track's timescale: taken off every
    /// sample's times.
    edit_offset: i64,
    /// trex's defaults: sample description index, duration, size, flags.
    defaults: (u32, u32, u32, u32),
    /// Where the next fragment starts if it has no tfdt.
    next_decode: u64,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    track: u64,
    /// Where its bytes start, counted from the start of the stream.
    offset: u64,
    size: u32,
    pts: Time,
    dts: Time,
    duration: Time,
    key: bool,
    description: u32,
}

struct Fragment {
    samples: Vec<Sample>,
    next: usize,
    /// Inside an mdat: where its payload ends (stream position).
    mdat_end: Option<u64>,
}

pub struct Parser {
    /// Stream position of the first byte of the next input.
    pos: u64,
    skip: u64,
    tracks: Vec<MovieTrack>,
    have_init: bool,
    fragment: Option<Fragment>,
}

fn be16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn be64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

/// A box header: type, header length, total size (None: to the end).
/// Ok(None) if cut short.
fn box_header(d: &[u8]) -> Result<Option<([u8; 4], usize, Option<u64>)>, &'static str> {
    if d.len() < 8 {
        return Ok(None);
    }
    let size = be32(d, 0).unwrap() as u64;
    let kind: [u8; 4] = d[4..8].try_into().unwrap();
    match size {
        0 => Ok(Some((kind, 8, None))),
        1 => {
            let Some(large) = be64(d, 8) else { return Ok(None) };
            if large < 16 {
                return Err("an MP4 box is damaged");
            }
            Ok(Some((kind, 16, Some(large))))
        }
        2..=7 => Err("an MP4 box is damaged"),
        _ => Ok(Some((kind, 8, Some(size)))),
    }
}

/// The boxes in `d`, as (type, body).
fn boxes(d: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> + '_ {
    let mut pos = 0usize;
    core::iter::from_fn(move || {
        let (kind, hlen, size) = box_header(d.get(pos..)?).ok()??;
        let end = match size {
            Some(s) => pos.checked_add(usize::try_from(s).ok()?)?,
            None => d.len(),
        };
        if end > d.len() {
            return None;
        }
        let body = &d[pos + hlen..end];
        pos = end;
        Some((kind, body))
    })
}

fn child<'a>(d: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(d).find(|b| &b.0 == kind).map(|b| b.1)
}

/// A full box's version, flags and the rest.
fn full(d: &[u8]) -> Option<(u8, u32, &[u8])> {
    let vf = be32(d, 0)?;
    Some(((vf >> 24) as u8, vf & 0xFF_FFFF, &d[4..]))
}

fn fourcc(k: &[u8; 4]) -> String {
    k.iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '?' }).collect()
}

impl Default for Parser {
    fn default() -> Self {
        Parser::new()
    }
}

impl Parser {
    pub fn new() -> Parser {
        Parser { pos: 0, skip: 0, tracks: Vec::new(), have_init: false, fragment: None }
    }

    pub fn in_media_segment(&self) -> bool {
        self.fragment.is_some()
    }

    pub fn reset(&mut self) {
        self.skip = 0;
        self.fragment = None;
        // Positions restart with whatever is appended next.
        self.pos = 0;
    }

    pub fn parse(&mut self, input: &[u8], out: &mut Output) -> ParseResult {
        let mut i = 0usize;
        let result = self.parse_inner(input, &mut i, out);
        self.pos += i as u64;
        result.map(|_| i)
    }

    fn parse_inner(&mut self, input: &[u8], i: &mut usize, out: &mut Output) -> Result<(), &'static str> {
        loop {
            if self.skip > 0 {
                let n = self.skip.min((input.len() - *i) as u64);
                *i += n as usize;
                self.skip -= n;
                if self.skip > 0 {
                    return Ok(());
                }
            }
            // Inside an mdat: hand out the samples whose bytes are here.
            if let Some(frag) = self.fragment.as_mut()
                && let Some(mdat_end) = frag.mdat_end {
                    let here = self.pos + *i as u64;
                    let have = self.pos + input.len() as u64;
                    while let Some(s) = frag.samples.get(frag.next) {
                        if s.offset < here {
                            return Err("an MP4 sample's data isn't in its mdat");
                        }
                        if s.offset >= mdat_end {
                            break;
                        }
                        let end = s.offset + s.size as u64;
                        if end > mdat_end {
                            return Err("an MP4 sample runs past its mdat");
                        }
                        if end > have {
                            break;
                        }
                        let at = (s.offset - self.pos) as usize;
                        out.push_frame(
                            ParsedFrame {
                                track: s.track,
                                pts: s.pts,
                                dts: s.dts,
                                duration: s.duration,
                                key: s.key,
                                discard_end: Time::ZERO,
                                description: s.description,
                                data: 0..0,
                            },
                            &input[at..at + s.size as usize],
                        );
                        frag.next += 1;
                    }
                    // Consume up to the next sample still to come, or the
                    // mdat's end.
                    let target = frag.samples.get(frag.next).map_or(mdat_end, |s| s.offset.min(mdat_end));
                    let upto = target.min(have);
                    *i = (upto - self.pos) as usize;
                    if upto < mdat_end {
                        return Ok(());
                    }
                    frag.mdat_end = None;
                    if frag.next == frag.samples.len() {
                        self.fragment = None;
                        out.items.push(Item::MediaEnd);
                    }
                    continue;
                }
            if *i == input.len() {
                return Ok(());
            }
            let Some((kind, hlen, size)) = box_header(&input[*i..])? else { return Ok(()) };
            let here = self.pos + *i as u64;
            if let Some(frag) = &self.fragment
                && &kind != b"mdat" {
                    if frag.next < frag.samples.len() {
                        return Err("an MP4 fragment's samples are missing");
                    }
                    self.fragment = None;
                    out.items.push(Item::MediaEnd);
                }
            match &kind {
                b"moov" | b"moof" | b"ftyp" => {
                    let size = size.ok_or("an MP4 box has no size")?;
                    if size > MAX_BOX {
                        return Err("an MP4 box is too big");
                    }
                    let end = *i + size as usize;
                    if end > input.len() {
                        return Ok(());
                    }
                    let body = &input[*i + hlen..end];
                    match &kind {
                        b"moov" => {
                            let init = self.moov(body)?;
                            self.have_init = true;
                            out.items.push(Item::Init(init));
                        }
                        b"moof" => {
                            if !self.have_init {
                                return Err("an MP4 media segment before its initialization segment");
                            }
                            let mut samples = self.moof(body, here)?;
                            samples.sort_by_key(|s| s.offset);
                            out.items.push(Item::MediaStart);
                            self.fragment = Some(Fragment { samples, next: 0, mdat_end: None });
                        }
                        _ => {}
                    }
                    *i = end;
                }
                b"mdat" => {
                    let size = size.ok_or("an MP4 mdat has no size")?;
                    match self.fragment.as_mut() {
                        Some(frag) => {
                            frag.mdat_end = Some(here + size);
                            *i += hlen;
                        }
                        None => {
                            *i += hlen;
                            self.skip = size - hlen as u64;
                        }
                    }
                }
                _ => {
                    let size = size.ok_or("an MP4 box has no size")?;
                    *i += hlen;
                    self.skip = size - hlen as u64;
                }
            }
        }
    }

    fn moov(&mut self, moov: &[u8]) -> Result<InitSegment, &'static str> {
        let mvhd = child(moov, b"mvhd").ok_or("an MP4 movie has no header")?;
        let (version, _, mvhd) = full(mvhd).ok_or("an MP4 movie header is damaged")?;
        let (movie_scale, movie_duration) = if version == 1 {
            (be32(mvhd, 16), be64(mvhd, 20))
        } else {
            (be32(mvhd, 8), be32(mvhd, 12).map(|d| if d == u32::MAX { u64::MAX } else { d as u64 }))
        };
        let movie_scale = movie_scale.ok_or("an MP4 movie header is damaged")?;
        let mvex = child(moov, b"mvex");
        let mut fragment_duration = None;
        let mut trex: Vec<(u32, (u32, u32, u32, u32))> = Vec::new();
        if let Some(mvex) = mvex {
            for (k, b) in boxes(mvex) {
                match &k {
                    b"mehd" => {
                        if let Some((v, _, b)) = full(b) {
                            fragment_duration = if v == 1 { be64(b, 0) } else { be32(b, 0).map(|d| d as u64) };
                        }
                    }
                    b"trex" => {
                        if let Some((_, _, b)) = full(b) {
                            let id = be32(b, 0).ok_or("an MP4 trex is damaged")?;
                            let d = (
                                be32(b, 4).unwrap_or(1),
                                be32(b, 8).unwrap_or(0),
                                be32(b, 12).unwrap_or(0),
                                be32(b, 16).unwrap_or(0),
                            );
                            trex.push((id, d));
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut tracks = Vec::new();
        for (k, trak) in boxes(moov) {
            if &k != b"trak" {
                continue;
            }
            let t = trak_box(trak, movie_scale)?;
            let defaults = trex.iter().find(|x| x.0 as u64 == t.info.id).map_or((1, 0, 0, 0), |x| x.1);
            tracks.push(MovieTrack { defaults, ..t });
        }
        if tracks.is_empty() {
            return Err("an MP4 movie has no tracks");
        }
        let duration = match fragment_duration.filter(|&d| d > 0) {
            Some(d) => Some(Time::from_ticks(d.min(i64::MAX as u64) as i64, movie_scale)),
            None => movie_duration
                .filter(|&d| d > 0 && d != u64::MAX)
                .map(|d| Time::from_ticks(d.min(i64::MAX as u64) as i64, movie_scale)),
        };
        // Keep where each track left off if the same tracks come again.
        for t in &mut tracks {
            if let Some(old) = self.tracks.iter().find(|o| o.info.id == t.info.id) {
                t.next_decode = old.next_decode;
            }
        }
        self.tracks = tracks;
        Ok(InitSegment {
            container: Container::Mp4,
            duration,
            tracks: self.tracks.iter().map(|t| t.info.clone()).collect(),
        })
    }

    fn moof(&mut self, moof: &[u8], moof_start: u64) -> Result<Vec<Sample>, &'static str> {
        let mut samples = Vec::new();
        let mut previous_end: Option<u64> = None;
        for (k, traf) in boxes(moof) {
            if &k != b"traf" {
                continue;
            }
            let tfhd = child(traf, b"tfhd").ok_or("an MP4 track fragment has no header")?;
            let (_, flags, tfhd) = full(tfhd).ok_or("an MP4 tfhd is damaged")?;
            let id = be32(tfhd, 0).ok_or("an MP4 tfhd is damaged")? as u64;
            let track = self.tracks.iter().position(|t| t.info.id == id).ok_or("an MP4 fragment for an unknown track")?;
            let mut at = 4;
            let mut field = |present: bool, wide: bool| -> Option<u64> {
                if !present {
                    return None;
                }
                let v = if wide { be64(tfhd, at) } else { be32(tfhd, at).map(|v| v as u64) };
                at += if wide { 8 } else { 4 };
                v
            };
            let base_offset = field(flags & 0x1 != 0, true);
            let description = field(flags & 0x2 != 0, false);
            let default_duration = field(flags & 0x8 != 0, false);
            let default_size = field(flags & 0x10 != 0, false);
            let default_flags = field(flags & 0x20 != 0, false);
            if base_offset.is_some() {
                return Err("an MP4 fragment gives an absolute data offset, which a stream can't use");
            }
            let t = &self.tracks[track];
            let description = description.map_or(t.defaults.0, |d| d as u32);
            let default_duration = default_duration.map_or(t.defaults.1, |d| d as u32);
            let default_size = default_size.map_or(t.defaults.2, |d| d as u32);
            let default_flags = default_flags.map_or(t.defaults.3, |d| d as u32);
            let base = if flags & 0x20000 != 0 { moof_start } else { previous_end.unwrap_or(moof_start) };
            let mut decode = match child(traf, b"tfdt").and_then(full) {
                Some((1, _, b)) => be64(b, 0).ok_or("an MP4 tfdt is damaged")?,
                Some((_, _, b)) => be32(b, 0).ok_or("an MP4 tfdt is damaged")? as u64,
                None => t.next_decode,
            };
            let (scale, edit, audio) = (t.timescale, t.edit_offset, t.info.kind == TrackKind::Audio);
            let mut data = base;
            for (k, trun) in boxes(traf) {
                if &k != b"trun" {
                    continue;
                }
                let (version, flags, b) = full(trun).ok_or("an MP4 trun is damaged")?;
                let count = be32(b, 0).ok_or("an MP4 trun is damaged")? as usize;
                let mut at = 4;
                if flags & 0x1 != 0 {
                    let offset = be32(b, at).ok_or("an MP4 trun is damaged")? as i32 as i64;
                    data = base.checked_add_signed(offset).ok_or("an MP4 trun's data offset is damaged")?;
                    at += 4;
                }
                let first_flags = if flags & 0x4 != 0 {
                    at += 4;
                    Some(be32(b, at - 4).ok_or("an MP4 trun is damaged")?)
                } else {
                    None
                };
                let per = [0x100, 0x200, 0x400, 0x800].iter().filter(|&&f| flags & f != 0).count() * 4;
                if b.len() < at + per * count {
                    return Err("an MP4 trun is damaged");
                }
                for n in 0..count {
                    let mut read = |present: bool| -> Option<u32> {
                        if !present {
                            return None;
                        }
                        at += 4;
                        be32(b, at - 4)
                    };
                    let duration = read(flags & 0x100 != 0).unwrap_or(default_duration);
                    let size = read(flags & 0x200 != 0).unwrap_or(default_size);
                    let sample_flags = read(flags & 0x400 != 0)
                        .or(if n == 0 { first_flags } else { None })
                        .unwrap_or(default_flags);
                    let cto = read(flags & 0x800 != 0).map_or(0, |c| if version == 0 { c as i64 } else { c as i32 as i64 });
                    let dts = decode as i64 - edit;
                    let next = (decode + duration as u64) as i64 - edit;
                    let start = Time::from_ticks(dts, scale);
                    let pts_ticks = dts + cto;
                    samples.push(Sample {
                        track: id,
                        offset: data,
                        size,
                        pts: Time::from_ticks(pts_ticks, scale),
                        dts: start,
                        duration: Time::from_ticks(next, scale) - start,
                        key: audio || sample_flags & 0x1_0000 == 0,
                        description: description.saturating_sub(1),
                    });
                    data += size as u64;
                    decode += duration as u64;
                }
            }
            previous_end = Some(data);
            self.tracks[track].next_decode = decode;
        }
        Ok(samples)
    }
}

fn trak_box(trak: &[u8], movie_scale: u32) -> Result<MovieTrack, &'static str> {
    let tkhd = child(trak, b"tkhd").ok_or("an MP4 track has no header")?;
    let (version, _, tkhd) = full(tkhd).ok_or("an MP4 track header is damaged")?;
    let (id, wh) = if version == 1 { (be32(tkhd, 16), 84) } else { (be32(tkhd, 8), 72) };
    let id = id.ok_or("an MP4 track header is damaged")? as u64;
    let width = be32(tkhd, wh).unwrap_or(0) >> 16;
    let height = be32(tkhd, wh + 4).unwrap_or(0) >> 16;
    let mdia = child(trak, b"mdia").ok_or("an MP4 track has no media")?;
    let mdhd = child(mdia, b"mdhd").ok_or("an MP4 track has no media header")?;
    let (version, _, mdhd) = full(mdhd).ok_or("an MP4 media header is damaged")?;
    let (scale, lang) = if version == 1 { (be32(mdhd, 16), be16(mdhd, 28)) } else { (be32(mdhd, 8), be16(mdhd, 16)) };
    let timescale = scale.filter(|&s| s > 0).ok_or("an MP4 track has no timescale")?;
    let handler = child(mdia, b"hdlr").and_then(|h| h.get(8..12)).unwrap_or(b"none");
    let kind = match handler {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        b"text" | b"subt" | b"sbtl" => TrackKind::Text,
        _ => TrackKind::Other,
    };
    let mut info = TrackInfo::new(id, kind);
    info.language = match lang {
        Some(l) if l != 0 && l != 0x7FFF => {
            [(l >> 10) & 31, (l >> 5) & 31, l & 31].iter().map(|&c| (c as u8 + 0x60) as char).collect()
        }
        _ => String::from("und"),
    };
    let stbl = child(mdia, b"minf").and_then(|m| child(m, b"stbl")).ok_or("an MP4 track has no sample table")?;
    // A stream's moov describes no samples itself.
    for table in [b"stts", b"stsc", b"stco"] {
        if let Some((_, _, b)) = child(stbl, table).and_then(full)
            && be32(b, 0).unwrap_or(0) != 0 {
                return Err("an MP4 initialization segment holds samples (it isn't fragmented)");
            }
    }
    let stsd = child(stbl, b"stsd").and_then(full).ok_or("an MP4 track has no sample description")?;
    // The first sample description says what the track is.
    if let Some((kind4, entry)) = boxes(stsd.2.get(4..).unwrap_or(&[])).next() {
        sample_entry(&mut info, &kind4, entry, width, height);
    }
    // The edit list: an optional empty edit (a delay), then where the
    // media starts.
    let mut edit_offset = 0i64;
    if let Some(elst) = child(trak, b"edts").and_then(|e| child(e, b"elst")).and_then(full) {
        let (v, _, b) = elst;
        let count = be32(b, 0).unwrap_or(0) as usize;
        let entry = if v == 1 { 20 } else { 12 };
        let mut delay = 0i64;
        for n in 0..count.min(2) {
            let at = 4 + n * entry;
            let (segment, media_time) = if v == 1 {
                (be64(b, at).unwrap_or(0) as i64, be64(b, at + 8).map_or(-1, |m| m as i64))
            } else {
                (be32(b, at).unwrap_or(0) as i64, be32(b, at + 4).map_or(-1, |m| m as i32 as i64))
            };
            if media_time == -1 {
                // An empty edit: the media starts this much later.
                delay += segment * timescale as i64 / movie_scale.max(1) as i64;
                continue;
            }
            edit_offset = media_time - delay;
            break;
        }
    }
    Ok(MovieTrack { info, timescale, edit_offset, defaults: (1, 0, 0, 0), next_decode: 0 })
}

/// Reads a sample entry (VisualSampleEntry or AudioSampleEntry) into the
/// track's codec, size and decoder configuration.
fn sample_entry(info: &mut TrackInfo, kind: &[u8; 4], entry: &[u8], width: u32, height: u32) {
    let mut kind = *kind;
    info.codec_name = fourcc(&kind);
    let visual = matches!(&kind, b"vp09" | b"av01" | b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"vp08" | b"encv");
    let children_at = if visual {
        info.width = be16(entry, 24).map_or(width, |w| w as u32);
        info.height = be16(entry, 26).map_or(height, |h| h as u32);
        78
    } else {
        let qt_version = be16(entry, 8).unwrap_or(0);
        info.channels = be16(entry, 16).unwrap_or(0) as u32;
        info.sample_rate = be32(entry, 24).unwrap_or(0) >> 16;
        match qt_version {
            1 => 28 + 16,
            2 => 28 + 36,
            _ => 28,
        }
    };
    let rest = entry.get(children_at..).unwrap_or(&[]);
    if &kind == b"encv" || &kind == b"enca" {
        info.encrypted = true;
        if let Some(frma) = child(rest, b"sinf").and_then(|s| child(s, b"frma"))
            && let Ok(original) = frma.get(..4).unwrap_or(b"????").try_into() {
                kind = original;
                info.codec_name = fourcc(&kind);
            }
    }
    match &kind {
        b"vp09" => {
            info.codec = Codec::Vp9;
            if let Some(vpcc) = child(rest, b"vpcC") {
                info.config = Vec::from(vpcc);
                // version 1: profile, level, bit depth (4 bits), chroma (3).
                if let Some((_, _, b)) = full(vpcc) {
                    let profile = b.first().copied().unwrap_or(0);
                    let depth = b.get(2).map_or(8, |x| x >> 4);
                    let chroma = b.get(2).map_or(0, |x| (x >> 1) & 7);
                    if profile != 0 || depth != 8 || chroma > 1 {
                        info.codec = Codec::Unsupported;
                    }
                }
            }
        }
        b"av01" => {
            info.codec = Codec::Av1;
            if let Some(av1c) = child(rest, b"av1C") {
                info.config = Vec::from(av1c);
            }
        }
        b"Opus" | b"opus" => {
            info.codec = Codec::Opus;
            info.seek_preroll = Time::ms(80);
            match child(rest, b"dOps").and_then(ops_to_opushead) {
                Some(head) => {
                    let pre_skip = u16::from_le_bytes([head[10], head[11]]);
                    info.channels = head[9] as u32;
                    info.codec_delay = Time::from_ticks(pre_skip as i64, 48_000);
                    info.sample_rate = 48_000;
                    info.config = head;
                }
                None => info.codec = Codec::Unsupported,
            }
        }
        _ => info.codec = Codec::Unsupported,
    }
    if (info.codec.is_video() && info.kind != TrackKind::Video) || (info.codec.is_audio() && info.kind != TrackKind::Audio) {
        info.codec = Codec::Unsupported;
    }
}
