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
| 4 | Streaming, and YouTube access | **Streaming playback done, verified**: WebM from the web plays as it arrives, with jumps anywhere (HTTP range requests, Cues or a search by time); checked in QEMU, sound sample by sample. YouTube itself paused: its media servers stop such clients after about a minute without a proof-of-origin token |
| 5 | AV1, 4K performance | **AV1 decoder done and verified; first speed round done**: all of AV1 (three profiles, 8/10/12-bit), bit-exact on all 242 of libaom's test vectors and on all 2,763 streams of the Argon conformance suite, with and without its AVX2 assembly (motion compensation, CDEF, deblocking, Wiener restoration), threads for tiles and filters, no per-frame copies or fresh buffers; plays in the Video app. First speed round: about 3.5x faster on inter video (160 frames/s for a 720p clip on one core of the build machine, 227 on eight), 1.7-1.8x on intra; in Genesis 2.2-4.7x on video on eight cores (196 frames/s at 720p) and 2.8-3.7x on one. Left: threads within a tile, more assembly (transforms, intra, self-guided restoration), an 8-bit path, then 4K |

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
Rust with SSE2 for free; Genesis programs were built for
`x86_64-unknown-none`, which has no SSE at all, so the parts still in plain
Rust cost more there. (Since part 67 programs are built with SSE2 too.)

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

`programs/video` plays a WebM (or IVF) file, VP9 or AV1: `video clip.webm`, or a URL
(`video http://host/clip.webm`: a WebM is streamed as it plays, see stage
4; anything else is read whole, up to 64 MB). It fits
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
   (Since part 67, programs are built for a target with hardware floating
   point, where intrinsics do give vector code; the assembly stays.)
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
**fixed-point** decoder, chosen when Genesis programs ran without the
FPU's vector registers (all integer: the `x86_64-unknown-none` build had
no floating-point calls at all). Programs have hardware floating point
since part 67; the fixed-point decoder stays, bit-exact.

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
  card (`target\audio.wav`, recorded at 48 kHz) sample by sample: the
  sound from the start, then from each seek target (decoded from its
  pre-roll exactly as the app does), every sample in place at the mixer's
  volume, with no gap or overlap at either jump.
- A clip whose sound starts mid-music, so the pre-skip's 312 samples are
  audible: all 8 s of it played exactly to the end, and those 312 samples
  are not in the recording, so the pre-skip is dropped (picture 5 ms behind
  the sound on average, 12 ms at worst, over 240 frames).

To repeat it: serve the clips with range requests (`python -I
tests/stream-server.py <folder> 8000`), run `.\run.ps1 -Release -Headless` with
the steps `@wait 40`, the test account's password, `@wait 25`,
`video http://10.0.2.2:8000/clip.webm`, `@wait 30`, then
`cargo run -p genesis-audio --example wavcheck --release -- clip.webm.opus.bit target\audio.wav`.

Not verified: real speakers on the Victus (only QEMU's emulated card);
surround (mapping family 1) files beyond the host test. (Longer streams:
stage 4's runs play 200-second ones.)

Not done: WebM's DiscardPadding (the few milliseconds of padding at the
very end of a stream), and other sound formats (Vorbis, AAC).

## Stage 4: streaming, and YouTube

**Where it stands (1 Dec 2026):** playing WebM from the web as it
arrives, with jumps anywhere in it, is done and verified. YouTube itself is
paused (below).

### Streaming playback (done, verified)

- **The streaming WebM reader** (`video/src/webm.rs`, `WebMStream`): bytes
  are pushed in as they arrive and frames come out as soon as whole blocks
  are in. It handles Segments and Clusters of unknown size, and the
  SeekHead, so Cues at the end of a file (where ffmpeg and mkvmerge put
  them) can be fetched on their own. It keeps the Cues (byte offsets for
  seeking), and seeks to a Cluster. It also notes each Cluster it passes,
  and whether what follows each has been read, so a player knows where it
  has gaps; and it finds the first Cluster in a few bytes from anywhere in
  a file (for files without Cues).
  `video/tests/webm_stream.rs` feeds all 331 WebM VP9 vectors and the A/V
  test clips in pieces of every size (down to a byte at a time): the frames
  are exactly the whole-file reader's (29,569 of them, in 337 files), 418
  seeks land where they should, the Cues come out the same whether read in
  place or fetched through the SeekHead (332 files), jumping ahead
  leaves a gap that reading across it later closes, and from 14,812
  places in the files the next Cluster is found exactly (never something
  in the frames that looks like one).
- **The Video app streams** (`programs/video/src/media.rs`):
  `video http://host/clip.webm` (or https) reads the file with part 27's
  streaming downloads (`genesis::net::Stream`) through that reader, 12 s
  ahead of what's playing, and lets go of what has been played (keeping
  5 s of sound back, for pausing). A jump within what has been read is
  immediate. Anywhere else, it asks the server for the file from the
  Cluster that holds the moment (and the sound's 80 ms pre-roll before
  it), and decodes from the first keyframe there. It finds that Cluster
  in the Cues, fetching them from the end of the file if the SeekHead says
  they're there. Failing that, it uses the Clusters already seen, where
  there's no gap after one. Failing that, it searches the gap by the
  Clusters' times (up to 14 range requests, each read only until a
  Cluster's start turns up). It follows redirects. It shows
  "Loading…" while it waits, and how far it has read on the bar. From a
  server that can't send ranges it plays straight through, and a jump
  says why it can't. Anything that isn't WebM is still read whole (up to
  64 MB).

**Verified in QEMU** (headless, the files served from the build machine
by `tests/stream-server.py`):

- A 200-second VP9 + Opus WebM with its Cues at the end (9.9 MB, 61
  Clusters, from `audio/tools/make_test_webm.py --cues=end`). It played
  from the start, made four jumps forward (each within what had been read),
  one back (fetched again, on the connection the kernel had kept open
  from fetching the Cues) and a click at 90% of the bar (fetched from its
  Cluster, found in the Cues), then played to the end: 1712 frames, with
  the picture 15 ms behind the sound on average.
- `audio/examples/wavcheck.rs` on the recording: every stretch of sound is
  the right one. After each jump it starts where it should, with the
  pre-roll and pre-skip exactly as on the build machine. The only breaks
  are 14 skips of exactly 2048 samples (43 ms). That's QEMU's emulated
  sound card (`hw/audio/hda-codec.c`): it holds 8 KiB of what it took
  from the ring and drops all of it when its output falls behind, as it
  does on a busy host. They happen even when nothing is being read, and
  they also account for the worst sync figure (94 ms), since the picture
  follows the card. wavcheck now looks for a stream going on after a break
  and names these.
- The same clip without Cues (made without `--cues`): a click at 90% of
  the bar found its Cluster by searching the Clusters' times (14 range
  requests). Then three jumps back: the first straight from the Clusters
  read since the click, and the other two by searching the gap between
  those and the ones read at the start. The recording shows every jump
  starting exactly where it should (180.33, 182.96, 177.96 and 172.96 s),
  and only 1589 frames were decoded in all (1050 shown). Earlier tries
  found two bugs, both fixed: the search misread Timecodes written with
  long size fields, so it fell back to decoding from 20 s on, all the way
  to 180 s; and Clusters seen before and after a jump were taken as one
  unbroken run.
- How often QEMU's card drops its buffer varies with what else the host
  is doing: never in one run, about 50 times in the busiest (other
  sessions were building, and the guest decoded 3-4 times slower than in
  the others). Two runs also had a few gaps of 4-15 ms of silence (five
  in one, one in another), after which the stream went on with nothing
  skipped; whether that was QEMU's card running short or Genesis held up
  isn't settled. The sound between them was always the right sound.

To repeat it: make the clips (`python -I audio/tools/make_test_webm.py
<vp9.ivf> <testvector.bit> 200 long-cues-end.webm 0 --cues=end`, and the
same without `--cues` for one with none), serve them (`python -I
tests/stream-server.py <folder> 8077`), run `.\run.ps1 -Release
-Headless` with the steps `@wait 40`, the test account's password,
`@wait 25`, `video http://10.0.2.2:8077/long-cues-end.webm`, then jumps
(`@key right`, `@key left`, or `@move 78 405` and `@click` for 90% of the
bar), then `cargo run -p genesis-audio --example wavcheck --release --
long-cues-end.webm.opus.bit target\audio.wav`.

Not verified yet: real web servers and HTTPS on the Victus over Wi-Fi; a
network slower than the video (the "Loading…" wait was only seen at
jumps); searching a file without Cues whose Clusters are big (these are
about 160 KB; the search reads up to 4 MB to find one).

### YouTube (paused)

A small YouTube client was written for route A (a crate,
`genesis-youtube`, kept out of the repository while this is paused): a
JSON reader, the search and player requests (YouTube's InnerTube API),
reading search results (title, channel, length, views, a thumbnail) and
formats, choosing VP9 (up to a height) and Opus (itag 251), and
recognising YouTube links. Its live test, talking to YouTube with curl,
found that search works without an account, and the player request gives
direct media addresses (no scrambled signature), whose first megabyte of
1080p VP9 and of the Opus track decode, including a seek through the
Cues.

The catch: without a proof-of-origin token, YouTube's media servers send
only about the first minute of each file to such a client and refuse
ranges after that. The token is YouTube's check that a real YouTube
player is asking. Getting around it isn't something Genesis will do, so
this route is paused there. The streaming playback above is what a
YouTube player needs, and works for any WebM on the web. YouTube's own
player in Genesis's browser (route B below) is the way that remains.

How the two routes compared, before the work began:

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

A was recommended: it needed only the decoders, WebM, HTTPS and streaming
downloads, weeks of work rather than many months. Of what it needed,
streaming downloads (part 27), the incremental WebM reader and playback
from range requests are done; the YouTube glue is written but paused, as
above. The risks named then still stand: YouTube changes its API often,
some clients' addresses carry a scrambled signature and an "n" parameter
transformed by YouTube's player JavaScript, and YouTube's Terms of
Service restrict watching other than through YouTube's own player.

## Stage 5: AV1, and 4K

AV1 is a much bigger format than VP9: 64x64 transforms, many more
prediction tools (chroma-from-luma, palette, intra block copy, wedge and
difference-weighted compound, warped and global motion, OBMC), CDEF,
loop restoration, super-resolution and film grain, and 10-bit. YouTube
serves some videos (and some 4K) only as AV1.

### The decoder

`av1/` (crate `genesis-av1`, `no_std`, no dependencies) decodes AV1: all
three profiles (8-, 10- and 12-bit; 4:2:0, 4:2:2, 4:4:4 and monochrome),
written from the AV1 specification and following its decoding process
closely (its variable names are kept, so the code can be checked against
the text):

- `header.rs` — sequence and frame headers, reference selection (short
  signalling), segmentation, quantizer, loop filter, CDEF, restoration,
  global motion and film grain parameters. `lib.rs` — OBUs (the
  low-overhead format of IVF/WebM/MP4, and Annex B's length-delimited
  one), `av1C` codec configuration, tile groups, reference updates,
  show-existing frames, spatial layers, output.
- `symbol.rs`, `cdf.rs` — the arithmetic decoder and its adaptive CDFs.
- `decode.rs`, `residual.rs` — partitions down to 4x4, every mode-info
  syntax element with its contexts, palette (with its colour cache and
  colour-index contexts), coefficients, transform types and sizes
  (including the inter transform tree).
- `intra.rs` — all intra modes: directional with edge filtering and
  upsampling, smooth, Paeth, DC, recursive filter intra, chroma from
  luma, palette. `mvpred.rs` — the motion vector stack (spatial,
  temporal and extra candidates), warp samples, motion field projection.
  `inter.rs` — 8-tap sub-pixel prediction with scaled references, local
  and global warped motion, compound average, distance-weighted, wedge
  and difference-weighted masks, inter-intra, OBMC, intra block copy.
- `txfm.rs` — DCT 4-64, ADST 4-16, flipped ADST, identity, Walsh-Hadamard.
- `lf.rs`, `cdef.rs`, `lr.rs`, `grain.rs` — the deblocking filter, CDEF,
  super-resolution upscaling, loop restoration (Wiener and self-guided),
  and film grain synthesis.
- The constants and every table (default CDFs, scans, quantizer lookups
  and matrices, filter taps, wedge codebooks, the Gaussian sequence...)
  are generated from the specification's own source by
  `av1/tools/gen_tables.py`, not typed by hand. (The script found one
  typo in that source, a missing comma in `Split_Tx_Size`, and handles
  it.)
- Threads: on a `Pool` (as VP9's), tiles decode in parallel, and so do
  bands of the deblocking filter, rows of CDEF blocks and restoration
  stripes.

**Verified:**

- `cargo test -p genesis-av1 --release` decodes all 242 of libaom's AV1
  test vectors (611 frames: every quantizer in 8 and 10 bits, 100 frame
  sizes, all-intra, size changes with scaled references, CDF updates,
  motion vectors, motion field projection, intra block copy, spatial and
  temporal layers, film grain, monochrome) and every frame's MD5 matches
  libaom's, with the AVX2 code and without, each on one thread and on
  eight; also in a debug build (no integer
  overflow). The vectors aren't in the repository; see
  `av1/tests/av1_vectors.rs`.
- `cargo test -p genesis-av1 --release --test argon` decodes **all 2,763
  streams of the Argon conformance suite** (29,811 frames), AOM's formal
  AV1 conformance streams, which are built to reach every syntax element
  and decoding path: profiles 0, 1 and 2; 8-, 10- and 12-bit; 4:2:0,
  4:2:2, 4:4:4 and monochrome; Annex B and low-overhead streams; the
  special (stress) sets and sequence changes. Every stream's MD5 (over all
  its frames, all layers) matches the suite's reference: with the AVX2
  code on one thread, and with `ARGON_PLAIN=1 ARGON_THREADS=8` (plain
  code, a pool of eight). That's the same
  set dav1d checks itself against (everything but large-scale tiles); it
  takes about 13 minutes on the build machine. The streams come from
  https://streams.videolan.org/argon/argon.tar.zst (2.6 GB, linked from
  dav1d's README; SHA-512 checked), kept outside the repository.
- `av1/tests/av1_damaged.rs` feeds the decoder damaged and cut-short
  packets and checks it refuses them without crashing (7,620 packets
  with `AV1_DAMAGE_ROUNDS=60`).

### Speed: the first round

`set_simd(false)` turns the AVX2 code off (it is used when CPUID and the OS
allow it); the tests decode every vector both ways, on one thread and on
eight, and every kernel has a unit test against plain arithmetic.

- **AVX2 assembly** (`av1/src/simd.rs`, naked functions as in
  `video/src/vp9/simd.rs`, since intrinsics compile to scalar code on
  Genesis's soft-float target): the 8-tap sub-pixel filters (two passes
  through a 16-bit intermediate, which every bit depth fits; 4-wide forms
  two rows at a time) and the compound average and distance-weighted
  blends; CDEF (unavailable samples marked 0x8000, so they never win the
  signed max or unsigned min and are constrained to nothing, as dav1d
  does); the deblocking filter (one kernel for 16 positions with per-lane
  filter lengths 4/6/8/16 and strengths, vertical edges through a 16x16
  transpose; generated by a script so the long filters' taps follow the
  specification's rule); the Wiener restoration filter.
- **Less work in plain Rust** (both paths): CDEF skips planes whose
  strengths are 0 and the direction search when nothing uses it; the
  inverse transforms skip all-zero rows and treat DC-only blocks as one
  value; the loop filter decides each edge before looking up strengths;
  restoration windows are row copies, the self-guided filter sums in 32
  bits with a table for its division and skips the rows radius 2 never
  reads; motion field estimation stores each projected vector once (the
  specification's seven per-reference arrays are worked out when a block
  asks); the arithmetic decoder reads through a 64-bit window instead of
  bit by bit; coefficient contexts come from a padded map of levels.
- **No copies or fresh memory per frame**: output frames share the
  reference picture; the current, CDEF and restoration pictures come from
  a pool (decoding writes every sample it later reads, so no clearing),
  and so does the frame state and each tile's buffers.

**Speed** (`cargo run -p genesis-av1 --release --example av1bench --
FILE [rounds] [threads] [plain]`, which also gives the processor time;
`--features profile` for where the time goes), on the i7-12650H, before
(the first version) and after: one thread pinned to one performance core,
eight threads to the six performance cores (the efficiency cores run the
same code about 1.5x slower), old and new builds taking turns, best of
three rounds of five:

| Clip | Threads | Before | After (plain) | After (AVX2) |
|---|---|---|---|---|
| 1280x720 inter (`av1-1-b8-03-sizeup.mkv`) | 1 | 45.3 frames/s | 62.4 | **159.5** |
| same | 8 | 64.6 | 97.4 | **226.7** |
| 640x360 10-bit inter, quantizer 40 | 1 | 32.6 | 40.0 | **98.4** |
| same | 8 | 65.5 | 90.5 | **154.1** |
| 352x288 all-intra | 1 | 49.2 | 84.0 | **90.6** |
| 1920x1080 intra block copy (2 frames) | 1 | 9.9 | 15.3 | **16.8** |
| 640x360 10-bit, quantizer 0 (near lossless) | 1 | 25.4 | 28.4 | **29.7** |

On inter content the time now goes to motion compensation (about a
quarter, nearly all in the assembly), restoration, the deblocking
filter, and mode and motion vector work; on intra content to reading
coefficients (about half) and the inverse transforms. Eight threads add
under half on these one-tile clips: only the filters run in parallel.

**In the Video app.** `programs/video/src/decoder.rs` picks the decoder by
the WebM codec (`V_VP9` or `V_AV1`, giving AV1 the track's `av1C`) or the
IVF fourcc (`VP90`, `AV01`; AV1 keyframes for seeking come from
`genesis_av1::is_keyframe`), and both run on the app's one thread pool.
Pictures are shown through `genesis_video::yuv::planes_to_rgb`, which
narrows 10- and 12-bit samples to 8 bits as it gathers them, handles any
chroma subsampling or monochrome, takes the matrix from AV1's CICP
`matrix_coefficients`, and feeds the same AVX2 colour kernel (checked to
give exactly `to_rgb`'s pixels for 8-bit 4:2:0 and a 10-bit copy).
Checked in Genesis (headless QEMU on the laptop through Windows'
hypervisor, AVX2, cycles at 2688 MHz): `video --bench` on libaom's
vectors over HTTP decodes every frame. On one virtual core, before and
after this round:

| Clip | Before | After |
|---|---|---|
| 1280x720 inter (WebM) | 175.6 M cycles a frame (15 frames/s) | **48.2 M (56 frames/s)** |
| 352x288 all-intra (IVF) | 262.6 M (10 frames/s) | **86.8 M (31 frames/s)** |
| 640x360 10-bit (quantizer 40) | 230.1 M (12 frames/s) | **81.5 M (33 frames/s)** |
| 1920x1080 intra, intra block copy | 774.9 M | 777.4 M (unchanged) |

Genesis's code is about three times slower than the same Rust on
Windows: programs build for a soft-float target, so the compiler can't
use SSE for any plain loop, and only the assembly is vectorised (the
1080p screen-content clip, nearly all coefficient reading and
reconstruction, gains nothing there yet). On eight virtual cores, the
best of two runs each, old and new taking turns (the same build still
varied by up to 2x from run to run, with other work on the host):

| Clip | Before | After |
|---|---|---|
| 1280x720 inter (WebM) | 64.2 M cycles a frame (42 frames/s) | **13.7 M (196 frames/s)** |
| 352x288 all-intra (IVF) | 55.1 M (49 frames/s) | **32.3 M (83 frames/s)** |
| 640x360 10-bit (quantizer 40) | 86.5 M (31 frames/s) | **38.8 M (69 frames/s)** |
| 1920x1080 intra, intra block copy | 251.3 M (10.7 frames/s) | **205.6 M (13.1 frames/s)** |

Every pass of the filters ends waiting for all eight threads, which is
slow when the hypervisor has parked some of them (on a busy host the
same clips took two to ten times as long on eight cores as here), so the
decoder now does three such waits for the deblocking filter instead of
six (all planes in one go).

### What's left for AV1

1. **Speed, the rest.** Threads within a tile first, which AV1 needs
   more than VP9 since many streams have one tile per frame (eight
   threads only gain about a third on such a stream now): run the filters
   a few superblock rows behind the tile decoder, then parse a superblock
   row (serial) while reconstructing earlier ones (parallel), and frame
   threads, as dav1d does. Then AVX2 for the inverse transforms, the
   intra modes, self-guided restoration, warped motion and the masked
   compounds; faster coefficient reading (still about half of intra-heavy
   decoding); an 8-bit sample path (u8 planes; 10-bit stays u16), which
   halves the memory traffic. dav1d decodes 4K60 on CPUs like this with
   all of that; *roughly 1-2 months* more of focused work to get near
   it.
2. Large-scale tile decoding (a special mode for VR/light fields, not in
   normal streams): not done, not needed for YouTube.

4K60 VP9 is stage 2's work carried further, guided by profiling. 4K frames
are 12 MB each and VP9 keeps up to 8 references, so memory for decoded
frames is around 150 MB at 4K (AV1 in 16-bit samples: twice that, until
the 8-bit path).
