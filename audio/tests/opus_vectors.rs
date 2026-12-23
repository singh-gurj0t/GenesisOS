//! The official Opus test vectors (RFC 6716 with the RFC 8251 update),
//! decoded and compared the way the RFC's own tools do it:
//!
//! - every packet's final range-coder state must equal the encoder's,
//!   which the `.bit` files record (so every symbol was decoded right);
//! - the decoded audio, mono and stereo, must pass `opus_compare`'s
//!   perceptual quality measure against the reference output (`.dec` for
//!   stereo, `m.dec` for mono), reimplemented here.
//!
//! The vectors aren't in the repository. Get them from opus-codec.org
//! (https://opus-codec.org/static/testvectors/opus_testvectors-rfc8251.tar.gz,
//! linked from https://opus-codec.org/testvectors/), unpack them, and
//! point `OPUS_VECTORS` at the `opus_newvectors` folder, or leave them in
//! `%LOCALAPPDATA%\genesis-os\opus\vectors\opus_newvectors`. Then:
//!
//!     cargo test -p genesis-audio --release
//!
//! Without the vectors the test says so and passes.

use std::path::PathBuf;

use genesis_audio::opus::Decoder;

fn vector_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("OPUS_VECTORS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/opus/vectors/opus_newvectors"),
    };
    dir.join("testvector01.bit").exists().then_some(dir)
}

/// The packets of a `.bit` file: (data, the encoder's final range).
fn packets(bytes: &[u8]) -> Vec<(&[u8], u32)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let range = u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap());
        pos += 8;
        out.push((&bytes[pos..pos + len], range));
        pos += len;
    }
    out
}

struct Decoded {
    pcm: Vec<i16>,
    range_mismatches: Vec<usize>,
}

/// Decodes like `opus_demo -d 48000 <channels>`.
fn decode(bytes: &[u8], channels: usize) -> Decoded {
    let mut dec = Decoder::new(channels);
    let mut pcm = Vec::new();
    let mut out = vec![0i16; 5760 * channels];
    let mut range_mismatches = Vec::new();
    let mut lost_prev = true;
    for (i, (data, range)) in packets(bytes).into_iter().enumerate() {
        let lost = data.is_empty();
        let n = match dec.decode(if lost { None } else { Some(data) }, &mut out, 5760) {
            Ok(n) => n,
            Err(e) => panic!("packet {i}: {e}"),
        };
        pcm.extend_from_slice(&out[..n * channels]);
        if range != 0 && !lost && !lost_prev && dec.final_range() != range {
            range_mismatches.push(i);
        }
        lost_prev = lost;
    }
    Decoded { pcm, range_mismatches }
}

// ---- opus_compare ----

const NBANDS: usize = 21;
const NFREQS: usize = 240;
const BANDS: [usize; NBANDS + 1] = [0, 2, 4, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 40, 48, 56, 68, 80, 96, 120, 156, 200];
const TEST_WIN_SIZE: usize = 480;
const TEST_WIN_STEP: usize = 120;

fn read_pcm16(bytes: &[u8], channels: usize) -> Vec<f32> {
    let frames = bytes.len() / (2 * channels);
    bytes[..frames * 2 * channels].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32).collect()
}

/// Per-frame power spectra (and band sums for `out`), as `band_energy`.
fn band_energy(out: Option<&mut [f32]>, ps: &mut [f32], input: &[f32], channels: usize, nframes: usize, window_sz: usize, step: usize, downsample: usize) {
    let pi = 3.14159265f32;
    let window: Vec<f32> = (0..window_sz).map(|j| 0.5 - 0.5 * ((2.0 * pi / (window_sz as f32 - 1.0)) * j as f32).cos()).collect();
    let cos: Vec<f32> = (0..window_sz).map(|j| ((2.0 * pi / window_sz as f32) * j as f32).cos()).collect();
    let sin: Vec<f32> = (0..window_sz).map(|j| ((2.0 * pi / window_sz as f32) * j as f32).sin()).collect();
    let ps_sz = window_sz / 2;
    let nbands = if out.is_some() { NBANDS } else { 0 };
    // Frames are independent: spread them over the cores.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let chunk = nframes.div_ceil(threads).max(1);
    let mut band_out = vec![0f32; nframes * NBANDS * channels];
    std::thread::scope(|s| {
        for (t, (ps_part, out_part)) in ps.chunks_mut(chunk * ps_sz * channels).zip(band_out.chunks_mut(chunk * NBANDS * channels)).enumerate() {
            let (window, cos, sin) = (&window, &cos, &sin);
            s.spawn(move || {
                let mut x = vec![0f32; channels * window_sz];
                for (k, (psf, outf)) in ps_part.chunks_mut(ps_sz * channels).zip(out_part.chunks_mut(NBANDS * channels)).enumerate() {
                    let xi = t * chunk + k;
                    for ci in 0..channels {
                        for xk in 0..window_sz {
                            x[ci * window_sz + xk] = window[xk] * input[(xi * step + xk) * channels + ci];
                        }
                    }
                    let mut xj = 0;
                    for bi in 0..NBANDS {
                        let mut p = [0f32; 2];
                        while xj < BANDS[bi + 1] {
                            for ci in 0..channels {
                                let mut ti = 0;
                                let (mut re, mut im) = (0f32, 0f32);
                                for xk in 0..window_sz {
                                    re += cos[ti] * x[ci * window_sz + xk];
                                    im -= sin[ti] * x[ci * window_sz + xk];
                                    ti += xj;
                                    if ti >= window_sz {
                                        ti -= window_sz;
                                    }
                                }
                                re *= downsample as f32;
                                im *= downsample as f32;
                                psf[xj * channels + ci] = re * re + im * im + 100000.0;
                                p[ci] += psf[xj * channels + ci];
                            }
                            xj += 1;
                        }
                        if nbands > 0 {
                            outf[bi * channels] = p[0] / (BANDS[bi + 1] - BANDS[bi]) as f32;
                            if channels == 2 {
                                outf[bi * channels + 1] = p[1] / (BANDS[bi + 1] - BANDS[bi]) as f32;
                            }
                        }
                    }
                }
            });
        }
    });
    if let Some(out) = out {
        out.copy_from_slice(&band_out);
    }
}

/// `opus_compare [-s] reference decoded` at 48 kHz: the quality in
/// percent (it passes at 0 and above) or an error.
fn opus_compare(reference: &[u8], decoded: &[u8], channels: usize) -> Result<f32, String> {
    let mut x = read_pcm16(reference, 2);
    let xlength = x.len() / 2;
    if channels == 1 {
        for i in 0..xlength {
            x[i] = 0.5 * (x[2 * i] + x[2 * i + 1]);
        }
        x.truncate(xlength);
    }
    let y = read_pcm16(decoded, channels);
    let ylength = y.len() / channels;
    if xlength != ylength {
        return Err(format!("sample counts don't match ({xlength} != {ylength})"));
    }
    if xlength < TEST_WIN_SIZE {
        return Err("too short".into());
    }
    let nframes = (xlength - TEST_WIN_SIZE + TEST_WIN_STEP) / TEST_WIN_STEP;
    let mut xb = vec![0f32; nframes * NBANDS * channels];
    let mut xs = vec![0f32; nframes * NFREQS * channels];
    let mut ys = vec![0f32; nframes * NFREQS * channels];
    band_energy(Some(&mut xb), &mut xs, &x, channels, nframes, TEST_WIN_SIZE, TEST_WIN_STEP, 1);
    band_energy(None, &mut ys, &y, channels, nframes, TEST_WIN_SIZE, TEST_WIN_STEP, 1);
    let c = channels;
    for xi in 0..nframes {
        for bi in 1..NBANDS {
            for ci in 0..c {
                xb[(xi * NBANDS + bi) * c + ci] += 0.1 * xb[(xi * NBANDS + bi - 1) * c + ci];
            }
        }
        for bi in (0..NBANDS - 1).rev() {
            for ci in 0..c {
                xb[(xi * NBANDS + bi) * c + ci] += 0.03 * xb[(xi * NBANDS + bi + 1) * c + ci];
            }
        }
        if xi > 0 {
            for bi in 0..NBANDS {
                for ci in 0..c {
                    xb[(xi * NBANDS + bi) * c + ci] += 0.5 * xb[((xi - 1) * NBANDS + bi) * c + ci];
                }
            }
        }
        if c == 2 {
            for bi in 0..NBANDS {
                let l = xb[(xi * NBANDS + bi) * c];
                let r = xb[(xi * NBANDS + bi) * c + 1];
                xb[(xi * NBANDS + bi) * c] += 0.01 * r;
                xb[(xi * NBANDS + bi) * c + 1] += 0.01 * l;
            }
        }
        for bi in 0..NBANDS {
            for xj in BANDS[bi]..BANDS[bi + 1] {
                for ci in 0..c {
                    xs[(xi * NFREQS + xj) * c + ci] += 0.1 * xb[(xi * NBANDS + bi) * c + ci];
                    ys[(xi * NFREQS + xj) * c + ci] += 0.1 * xb[(xi * NBANDS + bi) * c + ci];
                }
            }
        }
    }
    for bi in 0..NBANDS {
        for xj in BANDS[bi]..BANDS[bi + 1] {
            for ci in 0..c {
                let mut xtmp = xs[xj * c + ci];
                let mut ytmp = ys[xj * c + ci];
                for xi in 1..nframes {
                    let xtmp2 = xs[(xi * NFREQS + xj) * c + ci];
                    let ytmp2 = ys[(xi * NFREQS + xj) * c + ci];
                    xs[(xi * NFREQS + xj) * c + ci] += xtmp;
                    ys[(xi * NFREQS + xj) * c + ci] += ytmp;
                    xtmp = xtmp2;
                    ytmp = ytmp2;
                }
            }
        }
    }
    let max_compare = BANDS[NBANDS];
    let mut err = 0f64;
    for xi in 0..nframes {
        let mut ef = 0f64;
        for bi in 0..NBANDS {
            let mut eb = 0f64;
            for xj in BANDS[bi]..BANDS[bi + 1].min(max_compare) {
                for ci in 0..c {
                    let re = ys[(xi * NFREQS + xj) * c + ci] / xs[(xi * NFREQS + xj) * c + ci];
                    let mut im = (re as f64 - (re as f64).ln() - 1.0) as f32;
                    if (79..=81).contains(&xj) {
                        im *= 0.1;
                    }
                    if xj == 80 {
                        im *= 0.1;
                    }
                    eb += im as f64;
                }
            }
            eb /= ((BANDS[bi + 1] - BANDS[bi]) * c) as f64;
            ef += eb * eb;
        }
        ef /= NBANDS as f64;
        ef *= ef;
        err += ef * ef;
    }
    let err = (err / nframes as f64).powf(1.0 / 16.0);
    let q = 100.0 * (1.0 - 0.5 * (1.0 + err).ln() / 1.13f64.ln());
    if q < 0.0 { Err(format!("fails: internal weighted error {err}")) } else { Ok(q as f32) }
}

fn pcm_bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[test]
fn official_vectors() {
    let Some(dir) = vector_dir() else {
        eprintln!("Opus test vectors not found (see tests/opus_vectors.rs); skipping");
        return;
    };
    let only: Option<Vec<String>> = std::env::var("OPUS_ONLY").ok().map(|s| s.split(',').map(String::from).collect());
    let mut failures = Vec::new();
    for v in 1..=12 {
        let name = format!("testvector{v:02}");
        if let Some(only) = &only {
            if !only.contains(&format!("{v:02}")) {
                continue;
            }
        }
        let bits = std::fs::read(dir.join(format!("{name}.bit"))).unwrap();
        for channels in [2, 1] {
            let decoded = decode(&bits, channels);
            let reference = std::fs::read(dir.join(if channels == 2 { format!("{name}.dec") } else { format!("{name}m.dec") })).unwrap();
            let quality = opus_compare(&reference, &pcm_bytes(&decoded.pcm), channels);
            let label = if channels == 2 { "stereo" } else { "mono" };
            let ranges = if decoded.range_mismatches.is_empty() {
                "every final range matches".to_string()
            } else {
                format!("{} final ranges differ, first at packet {}", decoded.range_mismatches.len(), decoded.range_mismatches[0])
            };
            match &quality {
                Ok(q) => eprintln!("{name} {label}: passes, quality {q:.1}%; {ranges}"),
                Err(e) => eprintln!("{name} {label}: {e}; {ranges}"),
            }
            if quality.is_err() || !decoded.range_mismatches.is_empty() {
                failures.push(format!("{name} {label}"));
            }
        }
    }
    assert!(failures.is_empty(), "failed: {failures:?}");
}

/// The comparison must tell good audio from bad, or passing means
/// nothing: the reference against itself passes at 100%, and the same
/// audio 6 dB quieter, or with its second half silenced, fails.
#[test]
fn compare_rejects_wrong_audio() {
    let Some(dir) = vector_dir() else {
        eprintln!("Opus test vectors not found (see tests/opus_vectors.rs); skipping");
        return;
    };
    let reference = std::fs::read(dir.join("testvector11.dec")).unwrap();
    let pcm: Vec<i16> = reference.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let same = opus_compare(&reference, &pcm_bytes(&pcm), 2);
    assert!(same.as_ref().is_ok_and(|q| *q > 99.9), "identical audio: {same:?}");
    let quieter: Vec<i16> = pcm.iter().map(|s| s / 2).collect();
    let quieter = opus_compare(&reference, &pcm_bytes(&quieter), 2);
    assert!(quieter.is_err(), "6 dB quieter passed: {quieter:?}");
    let mut cut = pcm.clone();
    let half = cut.len() / 2;
    cut[half..].fill(0);
    let cut = opus_compare(&reference, &pcm_bytes(&cut), 2);
    assert!(cut.is_err(), "half-silenced passed: {cut:?}");
    eprintln!("opus_compare: identical {same:?}, 6 dB quieter {quieter:?}, half silenced {cut:?}");
}
