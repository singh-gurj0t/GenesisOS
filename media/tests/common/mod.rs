//! Test media for the MSE tests: reads local WebM files (with
//! `genesis-video`'s reader, independent of the parsers under test) and
//! cuts them into DASH-style streams — an initialization segment and media
//! segments, one track per stream or both muxed, as WebM or as fragmented
//! MP4 — the way a site's player would append them.
//!
//! The files aren't in the repository; `media_file` says where it looks.

#![allow(dead_code)]

use genesis_video::webm::{TrackKind, WebM};
use std::path::PathBuf;

/// A local test file: in MEDIA_TEST_DIR if set, else under
/// %LOCALAPPDATA%\genesis-os (opus/avtest for the A/V clips made by
/// audio/tools/make_test_webm.py, vp9/vectors for libvpx's vectors).
pub fn media_file(name: &str) -> Option<Vec<u8>> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os("MEDIA_TEST_DIR") {
        dirs.push(PathBuf::from(d));
    }
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(l).join("genesis-os");
        dirs.push(base.join("opus/avtest"));
        dirs.push(base.join("vp9/vectors"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file()).and_then(|p| std::fs::read(p).ok())
}

pub fn vectors_dir() -> Option<PathBuf> {
    let d = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/vp9/vectors");
    d.is_dir().then_some(d)
}

#[derive(Clone, Debug)]
pub struct Track {
    pub number: u64,
    pub video: bool,
    pub codec: String,
    pub private: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub rate: u32,
    pub channels: u32,
    pub codec_delay_ns: u64,
    pub seek_preroll_ns: u64,
    pub default_duration_ns: u64,
}

#[derive(Clone, Debug)]
pub struct Packet {
    pub track: u64,
    /// The block's own time (CodecDelay not taken off).
    pub time_ns: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

/// A file's tracks and packets, read whole.
#[derive(Clone, Debug)]
pub struct Source {
    pub tracks: Vec<Track>,
    pub packets: Vec<Packet>,
    pub duration_ns: Option<u64>,
}

pub fn read_webm(data: &[u8]) -> Source {
    let mut w = WebM::new(data).expect("a WebM file");
    let tracks = w
        .tracks
        .iter()
        .filter(|t| t.kind != TrackKind::Other)
        .map(|t| Track {
            number: t.number,
            video: t.kind == TrackKind::Video,
            codec: t.codec.to_string(),
            private: t.codec_private.to_vec(),
            width: t.width,
            height: t.height,
            rate: t.sample_rate,
            channels: t.channels,
            codec_delay_ns: t.codec_delay_ns,
            seek_preroll_ns: t.seek_preroll_ns,
            default_duration_ns: t.default_duration_ns,
        })
        .collect();
    let duration_ns = w.duration_ns;
    let mut packets = Vec::new();
    while let Some(p) = w.next_packet() {
        packets.push(Packet { track: p.track, time_ns: p.time_ns, key: p.keyframe, data: p.data.to_vec() });
    }
    Source { tracks, packets, duration_ns }
}

impl Source {
    pub fn video(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.video)
    }

    pub fn audio(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| !t.video)
    }

    pub fn packets_of(&self, track: u64) -> Vec<&Packet> {
        self.packets.iter().filter(|p| p.track == track).collect()
    }

    /// Segment boundaries at the video's keyframes (DASH segments start
    /// with one), or every `every_ns` for audio-only sources.
    pub fn boundaries(&self, every_ns: i64) -> Vec<i64> {
        match self.video() {
            Some(v) => self.packets.iter().filter(|p| p.track == v.number && p.key).map(|p| p.time_ns).collect(),
            None => {
                let end = self.packets.last().map_or(0, |p| p.time_ns);
                (0..).map(|i| i * every_ns).take_while(|&t| t <= end).collect()
            }
        }
    }
}

/// An initialization segment and media segments, with each segment's start.
#[derive(Clone, Debug)]
pub struct Stream {
    pub init: Vec<u8>,
    pub segments: Vec<Vec<u8>>,
    pub starts: Vec<i64>,
}

impl Stream {
    /// Everything, as one byte stream.
    pub fn all(&self) -> Vec<u8> {
        let mut v = self.init.clone();
        for s in &self.segments {
            v.extend_from_slice(s);
        }
        v
    }
}

/// Splits packets of `tracks` at `boundaries` (segment i holds packets with
/// time in [boundaries[i], boundaries[i+1])).
fn split<'a>(src: &'a Source, tracks: &[u64], boundaries: &[i64]) -> Vec<(i64, Vec<&'a Packet>)> {
    let mut out: Vec<(i64, Vec<&Packet>)> = boundaries.iter().map(|&b| (b, Vec::new())).collect();
    for p in src.packets.iter().filter(|p| tracks.contains(&p.track)) {
        let i = boundaries.iter().rposition(|&b| b <= p.time_ns).unwrap_or(0);
        out[i].1.push(p);
    }
    out.retain(|s| !s.1.is_empty());
    out
}

// ---- WebM writing ----

fn id_bytes(id: u32) -> Vec<u8> {
    let b = id.to_be_bytes();
    let skip = b.iter().position(|&x| x != 0).unwrap_or(3);
    b[skip..].to_vec()
}

pub fn el(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = id_bytes(id);
    v.push(0x01);
    v.extend_from_slice(&(payload.len() as u64).to_be_bytes()[1..]);
    v.extend_from_slice(payload);
    v
}

/// An element of unknown size (live streams; YouTube's clusters).
pub fn el_unknown(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = id_bytes(id);
    v.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    v.extend_from_slice(payload);
    v
}

pub fn el_uint(id: u32, v: u64) -> Vec<u8> {
    let b = v.to_be_bytes();
    let skip = b.iter().position(|&x| x != 0).unwrap_or(7);
    el(id, &b[skip..])
}

pub fn el_float(id: u32, v: f64) -> Vec<u8> {
    el(id, &v.to_be_bytes())
}

pub fn el_str(id: u32, s: &str) -> Vec<u8> {
    el(id, s.as_bytes())
}

pub fn ebml_header() -> Vec<u8> {
    el(
        0x1A45DFA3,
        &[el_uint(0x4286, 1), el_uint(0x42F7, 1), el_uint(0x42F2, 4), el_uint(0x42F3, 8), el_str(0x4282, "webm"), el_uint(0x4287, 4), el_uint(0x4285, 2)]
            .concat(),
    )
}

fn track_entry(t: &Track) -> Vec<u8> {
    let mut b = [el_uint(0xD7, t.number), el_uint(0x73C5, t.number), el_uint(0x83, if t.video { 1 } else { 2 }), el_str(0x86, &t.codec)].concat();
    if !t.private.is_empty() {
        b.extend(el(0x63A2, &t.private));
    }
    if t.default_duration_ns > 0 {
        b.extend(el_uint(0x23E383, t.default_duration_ns));
    }
    if t.codec_delay_ns > 0 {
        b.extend(el_uint(0x56AA, t.codec_delay_ns));
    }
    if t.seek_preroll_ns > 0 {
        b.extend(el_uint(0x56BB, t.seek_preroll_ns));
    }
    if t.video {
        b.extend(el(0xE0, &[el_uint(0xB0, t.width as u64), el_uint(0xBA, t.height as u64)].concat()));
    } else {
        b.extend(el(0xE1, &[el_float(0xB5, t.rate as f64), el_uint(0x9F, t.channels as u64)].concat()));
    }
    el(0xAE, &b)
}

/// A WebM stream of `tracks`, cut at `boundaries`: the Segment of unknown
/// size, as streams have it; Clusters of known size, or unknown if
/// `unknown_clusters`.
pub fn webm_stream(src: &Source, tracks: &[u64], boundaries: &[i64], unknown_clusters: bool) -> Stream {
    let mut info = el_uint(0x2AD7B1, 1_000_000);
    if let Some(d) = src.duration_ns {
        info.extend(el_float(0x4489, d as f64 / 1e6));
    }
    let entries: Vec<u8> = src.tracks.iter().filter(|t| tracks.contains(&t.number)).flat_map(track_entry).collect();
    let mut init = ebml_header();
    init.extend(el_unknown(0x18538067, &[el(0x1549A966, &info), el(0x1654AE6B, &entries)].concat()));
    let mut segments = Vec::new();
    let mut starts = Vec::new();
    for (start, packets) in split(src, tracks, boundaries) {
        let tc = packets.iter().map(|p| p.time_ns).min().unwrap() / 1_000_000;
        let mut body = el_uint(0xE7, tc as u64);
        for p in packets {
            let rel = (p.time_ns / 1_000_000 - tc) as i16;
            let mut b = vec![0x80 | p.track as u8];
            b.extend_from_slice(&rel.to_be_bytes());
            b.push(if p.key { 0x80 } else { 0 });
            b.extend_from_slice(&p.data);
            body.extend(el(0xA3, &b));
        }
        segments.push(if unknown_clusters { el_unknown(0x1F43B675, &body) } else { el(0x1F43B675, &body) });
        starts.push(start);
    }
    Stream { init, segments, starts }
}

// ---- Fragmented MP4 writing ----

pub fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(payload);
    v
}

pub fn full(kind: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut p = ((version as u32) << 24 | flags).to_be_bytes().to_vec();
    p.extend_from_slice(payload);
    bx(kind, &p)
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000];

fn matrix() -> Vec<u8> {
    MATRIX.iter().flat_map(|m| m.to_be_bytes()).collect()
}

fn mp4_scale(t: &Track) -> u32 {
    if t.video { 1000 } else { 48000 }
}

fn ticks(t: &Track, ns: i64) -> i64 {
    let s = mp4_scale(t) as i64;
    (ns * s + 500_000_000) / 1_000_000_000
}

fn pre_skip(t: &Track) -> u16 {
    if t.private.len() >= 12 { u16::from_le_bytes([t.private[10], t.private[11]]) } else { 0 }
}

fn sample_entry(t: &Track) -> Vec<u8> {
    if t.video {
        let mut p = vec![0u8; 6];
        p.extend_from_slice(&1u16.to_be_bytes());
        p.extend_from_slice(&[0u8; 16]);
        p.extend_from_slice(&(t.width as u16).to_be_bytes());
        p.extend_from_slice(&(t.height as u16).to_be_bytes());
        p.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        p.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        p.extend_from_slice(&[0u8; 4]);
        p.extend_from_slice(&1u16.to_be_bytes());
        p.extend_from_slice(&[0u8; 32]);
        p.extend_from_slice(&0x18u16.to_be_bytes());
        p.extend_from_slice(&0xFFFFu16.to_be_bytes());
        // vpcC: profile 0, level 1.0... (10), 8 bits, 4:2:0, primaries,
        // transfer, matrix unspecified (2), no init data.
        p.extend(full(b"vpcC", 1, 0, &[0, 10, (8 << 4) | (1 << 1), 2, 2, 2, 0, 0]));
        bx(b"vp09", &p)
    } else {
        let mut p = vec![0u8; 6];
        p.extend_from_slice(&1u16.to_be_bytes());
        p.extend_from_slice(&[0u8; 8]);
        p.extend_from_slice(&(t.channels as u16).to_be_bytes());
        p.extend_from_slice(&16u16.to_be_bytes());
        p.extend_from_slice(&[0u8; 4]);
        p.extend_from_slice(&(48000u32 << 16).to_be_bytes());
        // dOps from the OpusHead.
        let h = &t.private;
        let mut d = vec![0, h[9]];
        d.extend_from_slice(&pre_skip(t).to_be_bytes());
        d.extend_from_slice(&u32::from_le_bytes([h[12], h[13], h[14], h[15]]).to_be_bytes());
        d.extend_from_slice(&i16::from_le_bytes([h[16], h[17]]).to_be_bytes());
        d.push(h[18]);
        p.extend(bx(b"dOps", &d));
        bx(b"Opus", &p)
    }
}

fn trak(t: &Track) -> Vec<u8> {
    let mut tkhd = vec![0u8; 8];
    tkhd.extend_from_slice(&(t.number as u32).to_be_bytes());
    tkhd.extend_from_slice(&[0u8; 4]);
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&[0u8; 8]);
    tkhd.extend_from_slice(&[0, 0, 0, 0]);
    tkhd.extend_from_slice(&(if t.video { 0u16 } else { 0x0100 }).to_be_bytes());
    tkhd.extend_from_slice(&[0, 0]);
    tkhd.extend(matrix());
    tkhd.extend_from_slice(&(t.width << 16).to_be_bytes());
    tkhd.extend_from_slice(&(t.height << 16).to_be_bytes());
    let mut mdhd = vec![0u8; 8];
    mdhd.extend_from_slice(&mp4_scale(t).to_be_bytes());
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&0x55C4u16.to_be_bytes());
    mdhd.extend_from_slice(&[0, 0]);
    let mut hdlr = vec![0u8; 4];
    hdlr.extend_from_slice(if t.video { b"vide" } else { b"soun" });
    hdlr.extend_from_slice(&[0u8; 12]);
    hdlr.extend_from_slice(b"Genesis\0");
    let media_header = if t.video { full(b"vmhd", 0, 1, &[0u8; 8]) } else { full(b"smhd", 0, 0, &[0u8; 4]) };
    let dinf = bx(b"dinf", &full(b"dref", 0, 0, &[&1u32.to_be_bytes()[..], &full(b"url ", 0, 1, &[])].concat()));
    let empty = |k: &[u8; 4]| full(k, 0, 0, &0u32.to_be_bytes());
    let stbl = bx(
        b"stbl",
        &[
            full(b"stsd", 0, 0, &[&1u32.to_be_bytes()[..], &sample_entry(t)].concat()),
            empty(b"stts"),
            empty(b"stsc"),
            full(b"stsz", 0, 0, &[0u8; 8]),
            empty(b"stco"),
        ]
        .concat(),
    );
    let minf = bx(b"minf", &[media_header, dinf, stbl].concat());
    let mdia = bx(b"mdia", &[full(b"mdhd", 0, 0, &mdhd), full(b"hdlr", 0, 0, &hdlr), minf].concat());
    let mut parts = vec![full(b"tkhd", 0, 3, &tkhd)];
    if !t.video && pre_skip(t) > 0 {
        // Opus in ISO BMFF: the pre-skip is the edit list's start.
        let mut elst = 1u32.to_be_bytes().to_vec();
        elst.extend_from_slice(&0u32.to_be_bytes());
        elst.extend_from_slice(&(pre_skip(t) as u32).to_be_bytes());
        elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        parts.push(bx(b"edts", &full(b"elst", 0, 0, &elst)));
    }
    parts.push(mdia);
    bx(b"trak", &parts.concat())
}

fn opus_samples(p: &[u8]) -> i64 {
    let toc = p[0];
    let config = toc >> 3;
    let fs: i64 = if config < 12 {
        [480, 960, 1920, 2880][(config & 3) as usize]
    } else if config < 16 {
        [480, 960][(config & 1) as usize]
    } else {
        [120, 240, 480, 960][(config & 3) as usize]
    };
    let n = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (p[1] & 0x3F) as i64,
    };
    fs * n
}

/// A fragmented MP4 stream of `tracks`: ftyp + moov, then a moof + mdat per
/// segment (`default-base-is-moof`, tfdt version 1, as DASH packagers do).
pub fn mp4_stream(src: &Source, tracks: &[u64], boundaries: &[i64]) -> Stream {
    let chosen: Vec<&Track> = src.tracks.iter().filter(|t| tracks.contains(&t.number)).collect();
    let ftyp = bx(b"ftyp", &[&b"iso6"[..], &0u32.to_be_bytes(), b"iso6", b"dash", b"mp41"].concat());
    let mut mvhd = vec![0u8; 8];
    mvhd.extend_from_slice(&1000u32.to_be_bytes());
    mvhd.extend_from_slice(&0u32.to_be_bytes());
    mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
    mvhd.extend_from_slice(&[0u8; 10]);
    mvhd.extend(matrix());
    mvhd.extend_from_slice(&[0u8; 24]);
    mvhd.extend_from_slice(&99u32.to_be_bytes());
    let mut mvex = Vec::new();
    if let Some(d) = src.duration_ns {
        mvex.extend(full(b"mehd", 0, 0, &((d / 1_000_000) as u32).to_be_bytes()));
    }
    for t in &chosen {
        let mut trex = (t.number as u32).to_be_bytes().to_vec();
        trex.extend_from_slice(&1u32.to_be_bytes());
        trex.extend_from_slice(&[0u8; 12]);
        mvex.extend(full(b"trex", 0, 0, &trex));
    }
    let mut moov = full(b"mvhd", 0, 0, &mvhd);
    for t in &chosen {
        moov.extend(trak(t));
    }
    moov.extend(bx(b"mvex", &mvex));
    let init = [ftyp, bx(b"moov", &moov)].concat();

    // Each sample's duration: to the next packet of its track.
    let mut durations: std::collections::HashMap<(u64, usize), i64> = Default::default();
    for t in &chosen {
        let ps = src.packets_of(t.number);
        for (i, p) in ps.iter().enumerate() {
            let d = match ps.get(i + 1) {
                Some(n) => ticks(t, n.time_ns) - ticks(t, p.time_ns),
                None if t.video => ticks(t, t.default_duration_ns.max(1) as i64),
                None => opus_samples(&p.data),
            };
            durations.insert((t.number, i), d);
        }
    }
    let mut index: std::collections::HashMap<u64, usize> = Default::default();
    let mut segments = Vec::new();
    let mut starts = Vec::new();
    for (seq, (start, packets)) in split(src, tracks, boundaries).into_iter().enumerate() {
        // Per track: its samples (duration, size, key) and data.
        let mut runs: Vec<(&Track, i64, Vec<(i64, usize, bool)>, Vec<u8>)> = Vec::new();
        for t in &chosen {
            let mine: Vec<&&Packet> = packets.iter().filter(|p| p.track == t.number).collect();
            if mine.is_empty() {
                continue;
            }
            let first = index.entry(t.number).or_insert(0);
            let base = ticks(t, mine[0].time_ns);
            let mut samples = Vec::new();
            let mut data = Vec::new();
            for (k, p) in mine.iter().enumerate() {
                samples.push((durations[&(t.number, *first + k)], p.data.len(), p.key || !t.video));
                data.extend_from_slice(&p.data);
            }
            *first += mine.len();
            runs.push((t, base, samples, data));
        }
        let build = |offsets: &[u32]| -> Vec<u8> {
            let mut moof = full(b"mfhd", 0, 0, &(seq as u32 + 1).to_be_bytes());
            for (n, (t, base, samples, _)) in runs.iter().enumerate() {
                let tfhd = full(b"tfhd", 0, 0x20000, &(t.number as u32).to_be_bytes());
                let tfdt = full(b"tfdt", 1, 0, &(*base as u64).to_be_bytes());
                let mut trun = (samples.len() as u32).to_be_bytes().to_vec();
                trun.extend_from_slice(&offsets[n].to_be_bytes());
                for &(d, size, key) in samples {
                    trun.extend_from_slice(&(d as u32).to_be_bytes());
                    trun.extend_from_slice(&(size as u32).to_be_bytes());
                    trun.extend_from_slice(&(if key { 0x0200_0000u32 } else { 0x0101_0000 }).to_be_bytes());
                }
                let trun = full(b"trun", 0, 0x1 | 0x100 | 0x200 | 0x400, &trun);
                moof.extend(bx(b"traf", &[tfhd, tfdt, trun].concat()));
            }
            bx(b"moof", &moof)
        };
        let size = build(&vec![0; runs.len()]).len();
        let mut offsets = Vec::new();
        let mut at = size + 8;
        for r in &runs {
            offsets.push(at as u32);
            at += r.3.len();
        }
        let moof = build(&offsets);
        let mdat: Vec<u8> = runs.iter().flat_map(|r| r.3.iter().copied()).collect();
        let mut seg = bx(b"styp", &[&b"msdh"[..], &0u32.to_be_bytes(), b"msdh", b"msix"].concat());
        seg.extend(moof);
        seg.extend(bx(b"mdat", &mdat));
        segments.push(seg);
        starts.push(start);
    }
    Stream { init, segments, starts }
}

/// A small deterministic random number generator (for chunk sizes).
pub struct Lcg(pub u64);

impl Lcg {
    pub fn next(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n.max(1)
    }
}
