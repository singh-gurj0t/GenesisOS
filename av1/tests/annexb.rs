//! Annex B (length-delimited) input gives the same frames as the
//! low-overhead format: some of libaom's vectors are re-wrapped in Annex B
//! framing (each OBU without its size field, in one frame unit per
//! temporal unit) and checked against their MD5s. Skipped without the
//! vectors (see av1_vectors.rs).

use genesis_av1::Decoder;
use genesis_video::ivf::Ivf;
use std::path::PathBuf;

fn leb128(mut v: usize, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn read_leb128(d: &[u8]) -> (usize, usize) {
    let mut v = 0;
    for (i, &b) in d.iter().enumerate().take(8) {
        v |= ((b & 0x7f) as usize) << (7 * i);
        if b & 0x80 == 0 {
            return (v, i + 1);
        }
    }
    panic!("bad leb128")
}

/// A low-overhead temporal unit as an Annex B temporal unit (without its
/// leading size): one frame unit of OBUs without size fields.
fn to_annexb(tu: &[u8]) -> Vec<u8> {
    let mut frame_unit = Vec::new();
    let mut pos = 0;
    while pos < tu.len() {
        let h = tu[pos];
        let ext = ((h >> 2) & 1) as usize;
        assert!(h & 2 != 0, "low-overhead OBUs have sizes");
        let (size, n) = read_leb128(&tu[pos + 1 + ext..]);
        let mut obu = vec![h & !2];
        obu.extend_from_slice(&tu[pos + 1..pos + 1 + ext]);
        obu.extend_from_slice(&tu[pos + 1 + ext + n..pos + 1 + ext + n + size]);
        leb128(obu.len(), &mut frame_unit);
        frame_unit.extend_from_slice(&obu);
        pos += 1 + ext + n + size;
    }
    let mut out = Vec::new();
    leb128(frame_unit.len(), &mut out);
    out.extend_from_slice(&frame_unit);
    out
}

#[test]
fn annexb_matches() {
    let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("genesis-os/av1/vectors")) else { return };
    if !dir.is_dir() {
        eprintln!("AV1 test vectors not found; skipping");
        return;
    }
    let mut frames = 0;
    for name in ["av1-1-b8-02-allintra.ivf", "av1-1-b8-05-mv.ivf", "av1-1-b8-22-svc-L2T2-2.ivf", "av1-1-b10-23-film_grain-50.ivf"] {
        let Ok(data) = std::fs::read(dir.join(name)) else { continue };
        let expected: Vec<String> = std::fs::read_to_string(dir.join(format!("{name}.md5")))
            .unwrap()
            .lines()
            .filter_map(|l| l.split_whitespace().next().map(str::to_string))
            .collect();
        let mut dec = Decoder::new();
        let mut n = 0;
        for f in Ivf::new(&data).unwrap() {
            // Annex B gives every shown frame; libaom's MD5s have the last
            // of each temporal unit.
            if let Some(frame) = dec.decode_annexb(&to_annexb(f.data)).unwrap().pop() {
                assert_eq!(genesis_av1::md5::hex(&frame.md5()), expected[n], "{name} frame {n}");
                n += 1;
            }
        }
        assert_eq!(n, expected.len(), "{name}");
        frames += n;
    }
    eprintln!("{frames} frames from Annex B match");
}
