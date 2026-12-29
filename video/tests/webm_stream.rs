//! The streaming WebM reader ([`WebMStream`]) must hand out exactly the
//! frames the whole-file reader ([`WebM`]) does, however the file arrives:
//! here every WebM among the VP9 test vectors (see tests/vp9_vectors.rs for
//! where they come from) and any in `%LOCALAPPDATA%\genesis-os\opus\avtest`
//! (the VP9 + Opus clips audio/tools/make_test_webm.py makes) is fed in
//! pieces of random sizes. Also: Segments and Clusters of unknown size,
//! Cues, and seeking to a Cue.

use std::path::PathBuf;

use genesis_video::webm::{OwnedPacket, WebM, WebMStream};

fn files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(base) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else { return out };
    for dir in [base.join("genesis-os/vp9/vectors"), base.join("genesis-os/opus/avtest")] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "webm") {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    out
}

fn whole(data: &[u8]) -> Vec<OwnedPacket> {
    let mut w = WebM::new(data).unwrap();
    let mut out = Vec::new();
    while let Some(p) = w.next_packet() {
        out.push(OwnedPacket { track: p.track, time_ns: p.time_ns, keyframe: p.keyframe, data: p.data.to_vec() });
    }
    out
}

/// A small deterministic random number generator.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn streamed(data: &[u8], rng: &mut Rng, max_piece: u64) -> (Vec<OwnedPacket>, WebMStream) {
    let mut s = WebMStream::new();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let n = (1 + rng.next() % max_piece) as usize;
        let end = (pos + n).min(data.len());
        s.push(&data[pos..end]);
        pos = end;
        while let Some(p) = s.next_packet() {
            out.push(p);
        }
        assert!(s.problem().is_none(), "{:?}", s.problem());
    }
    s.finish();
    while let Some(p) = s.next_packet() {
        out.push(p);
    }
    (out, s)
}

#[test]
fn same_frames_as_whole_file() {
    let files = files();
    if files.is_empty() {
        eprintln!("no WebM files found; skipping");
        return;
    }
    let mut rng = Rng(0x9e3779b97f4a7c15);
    let mut frames = 0;
    let mut with_cues = 0;
    for path in &files {
        let data = std::fs::read(path).unwrap();
        let expected = whole(&data);
        for max_piece in [1u64, 7, 1000, 65536, 1 << 22] {
            // Byte by byte is slow for big files; do it for the small ones.
            if max_piece == 1 && data.len() > 200_000 {
                continue;
            }
            let (got, s) = streamed(&data, &mut rng, max_piece);
            assert_eq!(got.len(), expected.len(), "{} in pieces of up to {max_piece}: frame count", path.display());
            if let Some(i) = (0..got.len()).find(|&i| got[i] != expected[i]) {
                let d = |p: &OwnedPacket| format!("track {} at {} ns, key {}, {} bytes", p.track, p.time_ns, p.keyframe, p.data.len());
                panic!("{} in pieces of up to {max_piece}: frame {i} differs: {} instead of {}", path.display(), d(&got[i]), d(&expected[i]));
            }
            // Every Cue must point at a Cluster.
            for c in &s.cues {
                assert_eq!(&data[c.offset as usize..c.offset as usize + 4], &[0x1F, 0x43, 0xB6, 0x75], "{}: cue at {}", path.display(), c.offset);
            }
            if max_piece == 65536 && !s.cues.is_empty() {
                with_cues += 1;
            }
        }
        frames += expected.len();
    }
    eprintln!("{} files, {frames} frames, the same in every way they were cut; {with_cues} had Cues", files.len());
}

/// Seeking: jump to each Cue's Cluster and read on; the frames must be
/// the whole file's from that Cluster on.
#[test]
fn seeking_to_cues() {
    let mut tried = 0;
    for path in files() {
        let data = std::fs::read(&path).unwrap();
        let expected = whole(&data);
        let mut s = WebMStream::new();
        s.push(&data);
        s.finish();
        while s.next_packet().is_some() {}
        let cues = s.cues.clone();
        for c in cues.iter().rev().take(3) {
            s.seek(c.offset);
            s.push(&data[c.offset as usize..]);
            s.finish();
            let mut got = Vec::new();
            while let Some(p) = s.next_packet() {
                got.push(p);
            }
            assert!(!got.is_empty());
            let first = expected.iter().position(|p| *p == got[0]).expect("seeked frame not in the file");
            assert!(got[..] == expected[first..first + got.len()], "{}: after seeking to {}", path.display(), c.offset);
            assert_eq!(first + got.len(), expected.len());
            tried += 1;
        }
    }
    eprintln!("{tried} seeks checked");
}

/// An element with a 4-byte size (0x10 then three bytes).
fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut v = id.to_vec();
    v.push(0x10);
    v.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    v.extend_from_slice(body);
    v
}

fn unknown(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut v = id.to_vec();
    v.push(0x01);
    v.extend_from_slice(&[0xFF; 7]);
    v.extend_from_slice(body);
    v
}

/// A live-stream style file: Segment and Clusters of unknown size.
#[test]
fn unknown_sizes() {
    let ebml = el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"webm"));
    let info = el(&[0x15, 0x49, 0xA9, 0x66], &el(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]));
    let entry = [el(&[0xD7], &[1]), el(&[0x83], &[1]), el(&[0x86], b"V_VP9")].concat();
    let tracks = el(&[0x16, 0x54, 0xAE, 0x6B], &el(&[0xAE], &entry));
    let block = |time: i16, key: bool, payload: &[u8]| {
        let mut b = vec![0x81];
        b.extend_from_slice(&time.to_be_bytes());
        b.push(if key { 0x80 } else { 0 });
        b.extend_from_slice(payload);
        el(&[0xA3], &b)
    };
    let cluster1 = unknown(&[0x1F, 0x43, 0xB6, 0x75], &[el(&[0xE7], &[0]), block(0, true, b"one"), block(33, false, b"two")].concat());
    let cluster2 = unknown(&[0x1F, 0x43, 0xB6, 0x75], &[el(&[0xE7], &[0x03, 0xE8]), block(0, true, b"three")].concat());
    let file = [ebml, unknown(&[0x18, 0x53, 0x80, 0x67], &[info, tracks, cluster1, cluster2].concat())].concat();
    let mut rng = Rng(7);
    for max_piece in [1, 3, 50, 10_000] {
        let (got, s) = streamed(&file, &mut rng, max_piece);
        let summary: Vec<(i64, bool, &[u8])> = got.iter().map(|p| (p.time_ns / 1_000_000, p.keyframe, &p.data[..])).collect();
        assert_eq!(summary, vec![(0, true, &b"one"[..]), (33, false, &b"two"[..]), (1000, true, &b"three"[..])], "pieces of up to {max_piece}");
        assert_eq!(s.video_track().unwrap().codec, "V_VP9");
    }
}

/// Files that keep their Cues at the end say where in the SeekHead: a
/// player reads the header, fetches the Cues from there on their own, and
/// gets the same index as reading the whole file. The Clusters noted on
/// the way must be real Clusters, at the times the Cues give them.
#[test]
fn cues_found_through_the_seek_head() {
    let (mut via_seek_head, mut checked) = (0, 0);
    for path in files() {
        let data = std::fs::read(&path).unwrap();
        let mut whole_read = WebMStream::new();
        whole_read.push(&data);
        whole_read.finish();
        while whole_read.next_packet().is_some() {}
        if whole_read.cues.is_empty() {
            continue;
        }
        checked += 1;
        for seen in &whole_read.clusters {
            let offset = seen.offset as usize;
            assert_eq!(&data[offset..offset + 4], &[0x1F, 0x43, 0xB6, 0x75], "{}", path.display());
            if let Some(c) = whole_read.cues.iter().find(|c| c.offset == seen.offset) {
                assert_eq!(c.time_ns, seen.time_ns, "{}", path.display());
            }
            // Read straight through: nothing unseen after any of them.
            assert!(seen.next_seen, "{}", path.display());
        }
        // Just the start: up to the first frame.
        let mut s = WebMStream::new();
        let mut fed = 0;
        while s.next_packet().is_none() && fed < data.len() {
            let n = 4096.min(data.len() - fed);
            s.push(&data[fed..fed + n]);
            fed += n;
        }
        if let Some(at) = s.cues_offset {
            assert!(s.cues.is_empty());
            assert!(s.read_cues_element(&data[at as usize..]), "{}: no Cues at {at}", path.display());
            assert_eq!(s.cues, whole_read.cues, "{}", path.display());
            via_seek_head += 1;
        } else {
            // Then they came before the first frame.
            assert_eq!(s.cues, whole_read.cues, "{}", path.display());
        }
    }
    eprintln!("{checked} files with Cues; {via_seek_head} found through the SeekHead");
}

/// Jumping ahead leaves a gap in the Clusters seen, which a player must
/// not take for "nothing in between" (it would decode from far before
/// where it's going); reading across the gap later closes it.
#[test]
fn gaps_in_the_clusters_seen() {
    let mut checked = 0;
    for path in files() {
        let data = std::fs::read(&path).unwrap();
        let mut whole_read = WebMStream::new();
        whole_read.push(&data);
        whole_read.finish();
        while whole_read.next_packet().is_some() {}
        let all = whole_read.clusters.clone();
        if all.len() < 8 {
            continue;
        }
        checked += 1;
        let name = path.display();
        // Feeds `data[from..to]` and reads what it can.
        let feed = |s: &mut WebMStream, from: usize, to: usize| {
            for piece in data[from..to].chunks(4096) {
                s.push(piece);
                while s.next_packet().is_some() {}
            }
        };
        // The first two Clusters, then a jump to the third from the end,
        // read up to the start of the last.
        let mut s = WebMStream::new();
        feed(&mut s, 0, all[1].offset as usize + 64);
        let k = all.len() - 3;
        s.seek(all[k].offset);
        feed(&mut s, all[k].offset as usize, all[k + 2].offset as usize + 64);
        let offsets: Vec<u64> = s.clusters.iter().map(|c| c.offset).collect();
        assert_eq!(offsets, [all[0].offset, all[1].offset, all[k].offset, all[k + 1].offset, all[k + 2].offset], "{name}");
        for c in &s.clusters {
            assert_eq!(all.iter().find(|a| a.offset == c.offset).map(|a| a.time_ns), Some(c.time_ns), "{name}");
        }
        let linked: Vec<bool> = s.clusters.iter().map(|c| c.next_seen).collect();
        assert_eq!(linked, [true, false, true, true, false], "{name}");
        // Back to the second, and read on to where the jump went: the gap
        // is gone.
        s.seek(all[1].offset);
        feed(&mut s, all[1].offset as usize, all[k].offset as usize + 64);
        let seen: Vec<(i64, u64, bool)> = s.clusters.iter().map(|c| (c.time_ns, c.offset, c.next_seen)).collect();
        let want: Vec<(i64, u64, bool)> = all[..k + 3].iter().enumerate().map(|(i, a)| (a.time_ns, a.offset, i < k + 2)).collect();
        assert_eq!(seen, want, "{name}");
    }
    eprintln!("{checked} files with 8 Clusters or more");
}

/// Without Cues, a player finds a moment by fetching a little of the file
/// from some offset and looking for the first Cluster in it: from any
/// offset, that must be the next real Cluster, at its real time, and never
/// something in the frames that happens to look like one.
#[test]
fn finding_clusters_from_anywhere() {
    const LOOK: usize = 256 * 1024;
    let (mut files_checked, mut looks) = (0, 0);
    let mut rng = Rng(0x5eed_c1a5);
    for path in files() {
        let data = std::fs::read(&path).unwrap();
        let mut whole_read = WebMStream::new();
        whole_read.push(&data);
        whole_read.finish();
        while whole_read.next_packet().is_some() {}
        let all = whole_read.clusters.clone();
        if all.is_empty() {
            continue;
        }
        files_checked += 1;
        let name = path.display();
        // From each Cluster's start, just after it, and from random places.
        let mut from: Vec<usize> = all.iter().flat_map(|c| [c.offset as usize, c.offset as usize + 1]).collect();
        from.extend((0..40).map(|_| (rng.next() % data.len() as u64) as usize));
        for start in from {
            let end = (start + LOOK).min(data.len());
            let found = whole_read.find_cluster(&data[start..end]);
            // The next Cluster, if its header and Timecode are in the window.
            let next = all.iter().find(|c| c.offset as usize >= start);
            match next {
                Some(c) if c.offset as usize + 64 <= end => {
                    assert_eq!(found, Some((c.offset as usize - start, c.time_ns)), "{name} from {start}");
                }
                Some(_) => {}
                None => assert_eq!(found, None, "{name} from {start}"),
            }
            looks += 1;
        }
    }
    eprintln!("{files_checked} files, {looks} places looked from");
}
