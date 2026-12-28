# Video in Genesis

The goal: play YouTube at up to 4K on the HP Victus 15 (i7-12650H), from
scratch like the rest of Genesis. YouTube serves 4K only as VP9 (in WebM) or
AV1, with Opus (or AAC) audio, so the work goes bottom-up in five stages.
This page says where each stands, what's verified, and what's left, with
honest effort estimates. They're in focused working time, as a
developer who knows the formats would need; for scale, stage 1 (the VP9
decoder and WebM, verified) took one long Claude Code session.

| Stage | What | State |
|---|---|---|
| 1 | VP9 decoder (profile 0, 8-bit 4:2:0), WebM and IVF demuxers | **Done, verified** against all official conformance vectors |
| 2 | Video app; fast (threads, SIMD) | **Mostly done**: tile-column and loop-filter threads; AVX2 assembly for motion compensation, inverse transforms, the loop filter, the common intra modes and colour conversion, all bit-exact; ~98 frames/s on a 1080p test clip and ~65 on a 4K one inside Genesis. Left: threads within a tile, the directional intra modes in assembly, scaling with filtering |
| 3 | Opus audio, synchronized with the picture | **Done, verified**: the decoder passes all official test vectors; the Video app plays sound in sync (checked in QEMU, sample by sample) |
| 4 | YouTube access | Not started; route recommended below |
| 5 | AV1, 4K performance | Not started |

## Stage 1: VP9 and WebM (done)

`video/` (crate `genesis-video`, `no_std`, no dependencies):

- `vp9/` — the decoder. Everything profile 0 has: all block sizes and
  partitions, intra and inter prediction (8-tap regular/smooth/sharp and
  bilinear filters, compound prediction), the four transform sizes (DCT,
  ADST, lossless Walsh-Hadamard), segmentation, the loop filter,
  probability adaptation, tiles, superframes, hidden and show-existing
  frames, intra-only frames, and references of a different size (scaled
  motion compensation, as libvpx does it).
- `webm.rs` — Matroska/WebM: tracks, clusters, SimpleBlocks and
  BlockGroups, all three lacing kinds, unknown-size elements (live
  streams). `ivf.rs` — libvpx's simple test container.
- The constant tables (probabilities, scans, quantizers, filters, masks)
  and the 1-D inverse transforms are generated from libvpx's source by
  `video/tools/gen_tables.py` and `gen_txfm.py`, not typed by hand.

**Verified:** `cargo test -p genesis-video --release` decodes all 341 VP9
conformance vectors libvpx publishes (5,835 frames: every quantizer
including lossless, sizes from 8x8 to 4K, up to 16 tile columns and 4
tile rows, resizing with scaled references, show-existing and intra-only
frames, superframes, spatial layers) and every
frame's MD5 matches libvpx's. The vectors aren't in the repository; see
`video/tests/vp9_vectors.rs` for where they come from.

**Speed** on the i7-12650H, frames per second
(`cargo run -p genesis-video --example vp9bench --release -- FILE 3 [threads]`
on the build machine; `video --bench URL` inside Genesis, headless QEMU on
the same laptop through Windows' hypervisor with 8 cores and AVX2, cycles
counted at the processor's 2688 MHz):

| Clip | Size, tiles | First version (1 thread, plain) | Now, 1 thread | Now, 8 threads | Now, in Genesis |
|---|---|---|---|---|---|
| vp90-2-02-size-lf-1920x1080 (6.5 Mbit/s) | 1920x1080, 1 tile column | 25 | 100 | 115 | 98 |
| vp90-2-08-tile_1x8 | 3840x2160, 8 tile columns | 18 | 50 | 131 | 65 |
| vp90-2-08-tile-4x4 | 1920x1080, 4 columns, 4 rows | 34 | 113 | 222 | ~90 (5 frames) |

(Speeds vary by a few frames a second from run to run with the laptop's
power state. YouTube's 1080p VP9 runs at 2-4 Mbit/s and its 4K at 15-25
Mbit/s, so real 4K is heavier than this short test clip.)

Also: `video/tests/vp9_damaged.rs` feeds the decoder damaged and cut-short
packets (808 of them) and checks it refuses them without crashing, and the
vectors pass in a debug build too (no integer overflow on valid streams).
`cargo run -p genesis-video --example vp9dump -- FILE` lists a file's
packets, for debugging.

Where the time goes now (`--features profile`), inside Genesis on the
1080p clip: motion compensation 40%, reading coefficients 18%, modes and
motion vectors 15%, the loop filter 14%, inverse transforms 10%, intra
prediction under 1% (on the keyframe-heavy 4K clip: motion compensation
53%, intra 5%). On the build machine, the compiler vectorises some plain
Rust with SSE2 for free; Genesis programs are built for
`x86_64-unknown-none`, which has no SSE at all, so the parts still in plain
Rust cost more there.

One finding from profiling that matters beyond video: the `memcpy` and
`memset` Genesis programs get (compiler_builtins') run three `rep movs`
(or `rep stos`) instructions per call, and each has a start-up cost of
tens of cycles, so even a 4-byte copy costs 60-100 cycles. A decoder makes
thousands of short copies and fills per frame. The Video program got its
own (plain 8-byte moves up to 256 bytes, `rep movsb` beyond), which alone
took the 1080p clip from 42 to 30 million cycles a frame. It now lives in
the `genesis` crate (`user/src/mem.rs`, with a `memmove` too), so every
program gets it, and the kernel includes the same file: it calls these
over a thousand places, and had the same three-`rep` versions. Checked
against plain copies for every size to 600 at every alignment, and
`memmove` at every overlap.

## Stage 2: the Video app, and speed

`programs/video` plays a WebM (or IVF) file: `video clip.webm`, or a URL
(`video http://host/clip.webm`, up to 8 MB until streaming exists). It fits
the picture to the window (nearest pixel), converts YUV to RGB with the
stream's colour matrix (BT.601/709/2020, studio or full range), keeps time
from the frames' timestamps (dropping frames from the screen, never from
decoding, when behind), and seeks (Space, ←/→ 5 s, Home, click the bar).
When playback ends it prints its decoding speed to the terminal;
`video --bench clip.webm` decodes as fast as it can and prints that, and
what showing a frame at 1280x720 costs. It decodes on a pool of Genesis
threads (`programs/video/src/threads.rs`: as many as there are cores, up
to 8), and Files opens `.webm` and `.ivf` files in it (without reading
them into the kernel first: Video reads them itself). It has its own icon,
a play button on violet.

**Verified in Genesis** (headless QEMU on the laptop, through Windows'
hypervisor, so on the real processor): the app fetched the 1080p test clip
over HTTP from the host and played it to the end, picture and controls
right in the screenshots; opening a `.webm` from Files starts Video on
it. Speeds are in the table above (the first version did 18 frames/s at
1080p in Genesis). Without AVX2 (QEMU's plain processor) the plain code
runs: 22 frames/s at 1080p, 30 at 4K on 8 threads. Showing a frame in a
1280x720 window takes 2.3-2.9 ms with AVX2, 4.1 ms without. Not measured
yet: anything on the laptop itself, booted into Genesis. Headless QEMU's
clock runs several times slower than real time, so playback there crawls;
on hardware it keeps time.

Two things to know about memory: Genesis's program heap rounds each block
up to a power of two and never gives memory back, so a 4K frame takes
about 24 MB (VP9 keeps up to 8 references plus a few being shown), and a
program may have at most 1 GiB. Fine for 4K, but a smarter allocator for
big blocks would halve it.

What was done, and what's left:

1. **Kernel: save vector registers per thread.** The kernel used to zero
   SSE registers on every thread switch instead of saving them, so
   programs couldn't use SIMD at all. Needed: XSAVE/XRSTOR of each
   thread's state, with AVX and AVX2 turned on in XCR0 (and `-CpuFeatures`
   with AVX2 for QEMU tests). **Done**, checked headless by
   `programs/simdtest`.
2. **Kernel: threads in programs.** A call to start a thread in the same
   address space (with its own stack), a futex-style wait/wake, and exit
   and join. **Done**, same test.

   The catch it found: programs are built for `x86_64-unknown-none`, a
   soft-float target with no vector registers, so
   `#[target_feature(enable = "avx2")]` functions with `core::arch`
   intrinsics compile but come out as *scalar* code. (An earlier version
   of this page said they'd give AVX2; they don't.) The decoder's SIMD
   must be written in assembly: `#[unsafe(naked)]` functions with
   `naked_asm!`, as `programs/simdtest` does, chosen at run time by CPUID.
   The alternative, a hard-float custom target, would change how every
   program is built.
3. **Decoder threads. Done for tile columns and the loop filter.** The
   decoder is `no_std` and takes a `vp9::Pool` from whoever uses it. Each
   tile column decodes into a strip of its own (pixels, block info,
   contexts), copied into the frame afterwards, so threads share nothing
   mutable; tile rows go one after another. The loop filter then runs as a
   wavefront over superblock rows: a superblock waits until the row above
   has finished the one above-right of it, which keeps the result exactly
   raster order's. Checked: every vector decodes bit-exactly on 8 threads.
   **Left:** wavefront decoding *within* a tile, for streams with a single
   tile column (only their loop filter is parallel today): libvpx splits
   reading the bitstream (serial) from reconstruction (parallel by rows).
   *About 1 week.*
4. **SIMD (AVX2), in assembly. Done** for the 8-tap motion-compensation
   filters (horizontal, vertical, 2-D, exact 32-bit sums; 16 pixels at a
   time, with kernels of their own for blocks 4 and 8 wide, which are most
   of the work), compound averaging and block copies; the inverse
   transforms; the whole loop filter (one 16-line core for the 4-, 8- and
   16-tap filters, transposes for vertical edges); the DC, vertical,
   horizontal and TrueMotion intra modes; and YUV to RGB
   (`video/src/yuv.rs`). The 8-, 16- and 32-point transforms are compiled
   from libvpx's C, statement by statement, into assembly that runs eight
   transforms side by side (`video/tools/gen_txfm_avx2.py` writes
   `video/src/vp9/txfm_avx2.rs`); in 32-bit lanes that is exactly libvpx's
   arithmetic. All the rest is in `video/src/vp9/simd.rs`. Chosen at run
   time by CPUID (and XCR0), each checked against the plain code on all 341
   vectors (`vp9_vectors.rs` decodes each twice: plain on one thread, AVX2
   on 8; deliberately breaking any one of these makes it fail). **Left:**
   the six directional intra modes (5% on keyframe-heavy video); then
   coefficient reading, which is serial by nature. *2-3 days.*
5. **A faster display path.** Done: colour conversion with AVX2 (the
   nearest-pixel gather is still plain). **Left:** bilinear scaling, and
   letting the desktop's compositor scale. *2-3 days.*

Expected result: libvpx manages 4K60 VP9 on a CPU like this with AVX2 and 8
threads. Now: 1080p60 is there, even for single-tile streams (98
frames/s); the 4K test clip decodes at 65 frames/s in Genesis, so 4K30 is
there and 4K60 within reach. Real YouTube 4K (15-25 Mbit/s) is heavier
than this short clip, so it still needs measuring. Hardware decoding (the Intel
UHD's media engine, or the RTX 3050's NVDEC) isn't realistic from scratch:
the Intel engine is documented but a driver for it is months of work, and
NVDEC isn't documented.

## Stage 3: Opus and sync

YouTube pairs VP9 with Opus in WebM (itag 251, ~160 kbit/s), and Opus
decodes at 48 kHz, which is what Genesis's mixer plays, so no resampling.

### The decoder (done, verified)

`audio/` (crate `genesis-audio`, `no_std`, no dependencies) is an Opus
decoder: RFC 6716 with the RFC 8251 updates, a port of libopus 1.5.2's
**fixed-point** decoder, since Genesis programs run without the FPU's
vector registers (all integer: the `x86_64-unknown-none` build has no
floating-point calls at all).

- `opus/range.rs` — the range decoder.
- `opus/celt/` — CELT: band energies (coarse, fine, final), the bit
  allocator, PVQ with splitting, stereo (mid/side, intensity, dual), band
  folding, anti-collapse, the inverse MDCT on a mixed-radix FFT, the pitch
  post-filter, de-emphasis, and packet-loss concealment (pitch-based and
  noise-based; Opus also uses it to blend mode switches).
- `opus/silk/` — SILK: side information, shell-coded pulses, NLSFs and the
  LPC filters, pitch (LTP) and LPC synthesis, mid/side stereo, concealment,
  comfort noise, and the resampler up to 48 kHz.
- `opus/mod.rs` — the Opus layer: packet framing (codes 0-3, padding),
  SILK, CELT and hybrid frames, the transitions between them (redundant
  CELT frames, cross-fades), and the output gain.
- `opus/multistream.rs` — OpusHead (what WebM's CodecPrivate holds:
  channels, pre-skip, gain, mapping family 0 or 1) and multistream
  (surround) packets, mixed down to stereo.
- The tables (codebooks, probability models, band layouts, FFT twiddles,
  resampler filters) are generated from libopus's source by
  `audio/tools/gen_tables.py`, not typed by hand.

**Verified:** `cargo test -p genesis-audio --release` decodes all 12 of the
official test vectors (opus-codec.org, the RFC 8251 set; SILK, CELT and
hybrid at every bandwidth, mono and stereo, all frame sizes and packet
codes, mode switches) in both mono and stereo. Every packet's final
range-coder state equals the encoder's (so every symbol decodes exactly),
and the output passes the RFC's `opus_compare` measure (reimplemented in
the test) against the reference output: quality 91.7-100% in stereo, 91.4-98.5%
in mono. The test also checks that the measure fails audio that's 6 dB too
quiet or half missing. Multistream is checked by building three-channel
packets out of a vector's packets (there are no official multistream
vectors). Speed: about 540 times faster than real time on the
i7-12650H (`cargo run -p genesis-audio --example opusbench --release`),
so a fraction of a percent of one core.

### Sound in the Video app

- The kernel's mixer now knows, for each program, which of its samples
  are in the sound card's ring and where the card is playing, so
  `genesis::audio::pending()` says how many of the samples a program
  queued haven't been heard yet; `genesis::audio::flush()` drops what
  hasn't been mixed (for seeking).
- `programs/video/src/sound.rs` decodes the WebM's Opus track a little
  ahead (300 ms) and queues it without ever waiting. Its clock is the
  media time of the first sample queued plus what has been heard since,
  and the picture is timed against it (the system clock takes over only
  when there's no sound card, or after the sound ends).
- Each packet's samples start at its block time minus WebM's CodecDelay
  (the pre-skip); samples before the start time are decoded and dropped.
  That drops the pre-skip at the start, and after a seek decodes from the
  SeekPreRoll (80 ms) earlier, so the decoder has settled by the first
  sample heard. Pausing stops the sound; playing restarts it at the
  picture's time.

**Verified in QEMU** (headless, so the guest's own clock runs several times
slower than real time while the sound card keeps real time; the picture
follows the sound card, so it plays at the right speed anyway):

- A 20-second VP9 + Opus WebM (made from the official vectors by
  `audio/tools/make_test_webm.py`, since there's no encoder here), played
  over HTTP with a jump forward and one back during playback: all 600
  frames were shown 5 ms after the sound on average, 12 ms at worst (the
  app measures it for every frame and prints it at the end).
- `audio/examples/wavcheck.rs` then follows QEMU's recording of the sound
  card (`targetudio.wav`, recorded at 48 kHz) sample by sample: the
  sound from the start, then from each seek target (decoded from its
  pre-roll exactly as the app does), every sample in place at the mixer's
  volume, with no gap or overlap at either jump.
- A clip whose sound starts mid-music, so the pre-skip's 312 samples are
  audible: all 8 s of it played exactly to the end, and those 312 samples
  are not in the recording, so the pre-skip is dropped (picture 5 ms behind
  the sound on average, 12 ms at worst, over 240 frames).

To repeat it: serve the clips (`python -I -m http.server 8000 --bind
127.0.0.1 --directory <folder>`), run `.
un.ps1 -Release -Headless` with
the steps `@wait 40`, the test account's password, `@wait 25`,
`video http://10.0.2.2:8000/clip.webm`, `@wait 30`, then
`cargo run -p genesis-audio --example wavcheck --release -- clip.webm.opus.bit targetudio.wav`.

Not verified: real speakers on the Victus (only QEMU's emulated card);
longer streams than 20 s; surround (mapping family 1) files beyond the
host test.

Not done: WebM's DiscardPadding (the few milliseconds of padding at the
very end of a stream), and other sound formats (Vorbis, AAC).

## Stage 4: YouTube

Two routes were weighed:

**A. A dedicated app speaking YouTube's InnerTube API** (as NewPipe,
yt-dlp and Invidious do): POST to `youtubei/v1/player` with a client
context, read `streamingData.adaptiveFormats`, pick VP9 (itag 248 1080p,
271 1440p, 313/315 4K) and Opus (251), and fetch the WebM media with HTTP
range requests from googlevideo.com. Plus search (`youtubei/v1/search`) and
thumbnails (JPEG/WebP).

**B. `<video>` and Media Source Extensions in the browser**: YouTube's web
player is several megabytes of modern JavaScript (and a Polymer UI) that
needs MSE, the full media element API, and a far more complete JS engine
(generators, modules, and much more) and CSS than Genesis's browser has.

**Recommendation: A.** It needs only the decoders, WebM, HTTPS and a
streaming download API, all of which Genesis has or is building, and it's
weeks of work rather than many months. B makes the browser better at the
whole web, but YouTube is one of the hardest sites there is, and it would
still need everything A's media pipeline needs.

What A needs, and its risks:

- **Streaming downloads**: today a fetch returns the whole response, up to
  8 MB. Playback needs range requests read as they arrive, in a buffer,
  with flow control. (This is in `kernel/src/net`, so it should be
  coordinated with the Wi-Fi work there.) *About 1 week.*
- **An incremental WebM demuxer** that takes data as it arrives (today's
  works on a whole file in memory). *2-3 days.*
- **The YouTube glue**: player requests, format choice, adaptive quality
  by measured bandwidth, search UI. *1-2 weeks.*
- **Risk**: YouTube changes its API often. Some clients' URLs carry a
  scrambled signature and an "n" parameter that must be transformed by
  functions in YouTube's player JavaScript, and YouTube increasingly asks
  for proof-of-origin tokens. Lightweight clients keep up by updating
  regularly; Genesis's glue should be small and isolated so it can too.
  Running the extracted transform functions may need Genesis's JS engine.
- **Terms**: YouTube's Terms of Service restrict watching other than
  through YouTube's own player. That's the user's call to make; nothing is
  built for it yet.

## Stage 5: AV1, and 4K

AV1 is a much bigger format than VP9: 64x64 transforms, many more
prediction tools (chroma-from-luma, palette, intra block copy, wedge and
difference-weighted compound, warped and global motion, OBMC), CDEF,
loop restoration, super-resolution and film grain, and 10-bit. A decoder
that passes the AOM conformance vectors is roughly **3-6 months**; dav1d
(the fastest one) took a team about a year. Since YouTube still serves VP9
up to 4K for nearly all videos, AV1 should come after VP9 is fast and
YouTube works.

4K60 VP9 is stage 2's work carried further, guided by profiling. 4K frames
are 12 MB each and VP9 keeps up to 8 references, so memory for decoded
frames is around 150 MB at 4K.
