//! OpusHead parsing and multistream (surround) decoding.
//!
//! There are no official multistream vectors, so this builds three-channel
//! (left, centre, right; mapping family 1) packets from test vector 07's
//! packets, with the first stream self-delimited as RFC 6716 appendix B
//! describes, and checks the result against decoding each stream alone.
//! Needs the vectors (see tests/opus_vectors.rs); without them only the
//! header tests run.

use std::path::PathBuf;

use genesis_audio::opus::{Decoder, MultistreamDecoder, OpusHead};

#[test]
fn parses_opus_head() {
    // Family 0 stereo, pre-skip 312, 48 kHz, gain -2.5 dB (Q7.8).
    let mut h = b"OpusHead".to_vec();
    h.extend_from_slice(&[1, 2]);
    h.extend_from_slice(&312u16.to_le_bytes());
    h.extend_from_slice(&48000u32.to_le_bytes());
    h.extend_from_slice(&(-640i16).to_le_bytes());
    h.push(0);
    let head = OpusHead::parse(&h).unwrap();
    assert_eq!((head.channels, head.pre_skip, head.output_gain, head.streams, head.coupled_streams), (2, 312, -640, 1, 1));
    // Family 1, 5.1: 4 streams, 2 coupled.
    let mut h = b"OpusHead".to_vec();
    h.extend_from_slice(&[1, 6, 0x38, 1, 0x80, 0xbb, 0, 0, 0, 0, 1, 4, 2, 0, 4, 1, 2, 3, 5]);
    let head = OpusHead::parse(&h).unwrap();
    assert_eq!((head.channels, head.streams, head.coupled_streams, head.mapping.clone()), (6, 4, 2, vec![0, 4, 1, 2, 3, 5]));
    assert!(OpusHead::parse(b"OpusTags\x01\x02").is_err());
    // A mapping pointing past the decoded channels.
    let mut bad = h.clone();
    bad[21] = 9;
    assert!(OpusHead::parse(&bad).is_err());
}

fn vector_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("OPUS_VECTORS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/opus/vectors/opus_newvectors"),
    };
    dir.join("testvector07.bit").exists().then_some(dir)
}

fn packets(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 8;
        out.push(&bytes[pos..pos + len]);
        pos += len;
    }
    out
}

/// A one-frame (code 0) packet in self-delimited form.
fn self_delimited(p: &[u8]) -> Vec<u8> {
    assert_eq!(p[0] & 3, 0);
    let n = p.len() - 1;
    let mut out = vec![p[0]];
    if n < 252 {
        out.push(n as u8);
    } else {
        let b0 = 252 + ((n - 252) & 3);
        out.push(b0 as u8);
        out.push(((n - b0) / 4) as u8);
    }
    out.extend_from_slice(&p[1..]);
    out
}

#[test]
fn three_channel_stream() {
    let Some(dir) = vector_dir() else {
        eprintln!("Opus test vectors not found; skipping");
        return;
    };
    let bits = std::fs::read(dir.join("testvector07.bit")).unwrap();
    let mut h = b"OpusHead".to_vec();
    // 3 channels (L, C, R), 2 streams, 1 coupled: L = stream 0 left,
    // C = stream 1, R = stream 0 right.
    h.extend_from_slice(&[1, 3, 0, 0, 0x80, 0xbb, 0, 0, 0, 0, 1, 2, 1, 0, 2, 1]);
    let head = OpusHead::parse(&h).unwrap();
    let mut ms = MultistreamDecoder::new(&head, 2).unwrap();
    let mut stereo = Decoder::new(2);
    let mut mono = Decoder::new(1);
    let mut out = vec![0i16; 5760 * 2];
    let mut s = vec![0i16; 5760 * 2];
    let mut m = vec![0i16; 5760];
    for (i, p) in packets(&bits).into_iter().take(800).enumerate() {
        let mut packet = self_delimited(p);
        packet.extend_from_slice(p);
        let n = ms.decode(Some(&packet), &mut out).unwrap();
        let n1 = stereo.decode(Some(p), &mut s, 5760).unwrap();
        let n2 = mono.decode(Some(p), &mut m, 5760).unwrap();
        assert_eq!((n, n), (n1, n2), "packet {i}");
        // Weights: L and R 16384, centre 11585 each side, scaled by
        // 16384 / (16384 + 11585).
        let w = |x: i32| (x as i64 * 16384 / (16384 + 11585)) as i32;
        for k in 0..n {
            let (l, r, c) = (s[2 * k] as i32, s[2 * k + 1] as i32, m[k] as i32);
            let el = ((l * w(16384) + c * w(11585) + 8192) >> 14).clamp(-32768, 32767);
            let er = ((r * w(16384) + c * w(11585) + 8192) >> 14).clamp(-32768, 32767);
            assert_eq!((out[2 * k] as i32, out[2 * k + 1] as i32), (el, er), "packet {i} sample {k}");
        }
    }
}
