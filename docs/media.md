# Video in web pages

The goal: `<video>` and `<audio>` in Browser working the way they do in
Chrome, far enough that YouTube's own watch page and player can play
videos (the legitimate route: Browser runs YouTube's scripts as served,
identifying itself honestly; see "YouTube" below). `docs/video.md` covers
the decoders and the Video app; this page covers what web pages need on top
of them.

Sites play video one of two ways:

- **A URL** (`<video src="clip.webm">`): the browser fetches the file and
  plays it.
- **Media Source Extensions (MSE)**: the site's script fetches the media
  itself, in segments, and appends them to a `SourceBuffer` (YouTube,
  Netflix, Twitch and most big sites do this, to switch quality as the
  connection changes).

Both need the same model of the media element underneath. That model is
`media/` (crate `genesis-media`, `no_std`, no dependencies); Browser plays
through it (phase 2).

| Part | What | State |
|---|---|---|
| 1 | `genesis-media`: the media element's model, MSE, WebM and fragmented MP4 byte streams | **Done, tested** on the build machine |
| 2 | Browser: `<video>` and `<audio>` in pages, controls and full screen, decoding on threads, sound in sync, the script bindings | **Done, checked in QEMU** (see [Phase 2](#phase-2-in-browser)) |
| 3 | YouTube's watch page, tried honestly | See [YouTube](#youtube) |

## Phase 1: `genesis-media` (done)

One `Media` per page holds every media element, `MediaSource` and
`SourceBuffer` by handle, so the algorithms that cross between them can
(MSE sets the element's ready state; seeking reads the SourceBuffers).
Scripts' calls map onto its methods one to one; what the specs say happens
later comes out of `take_tasks()`, in order: events to fire, `play()`
promises to settle, fetches to start. The host calls `process()` after each
script (the work the specs do "in parallel": parsing appended bytes,
removals, finishing seeks, choosing the resource) and `tick(now)` while
anything plays.

- **The media element** (`element.rs`): `networkState`, `readyState`,
  `currentTime` (with the spec's official playback position), `duration`,
  `paused`, `ended`, `seeking`, `buffered`, `seekable`, `played`,
  `playbackRate` and `defaultPlaybackRate`, `volume` and `muted`,
  `autoplay`, `loop`, `preload`, `error`; `load()`, `play()` (a promise),
  `pause()`, `fastSeek()`; the load and resource selection algorithms, the
  ready state's events (`loadedmetadata`, `loadeddata`, `canplay`,
  `canplaythrough`, `playing`, `waiting`), seeking that waits for data,
  `timeupdate` every 250 ms, `progress` every 350 ms, `ended` (and `loop`),
  and Chrome's autoplay rule (muted media may autoplay; with sound, only
  after the user has interacted with the page). `getVideoPlaybackQuality()`'s
  counts come from the player.
- **MSE** (`mse.rs`), following the W3C spec's algorithms by name:
  `addSourceBuffer`, `removeSourceBuffer`, `endOfStream`, `duration`,
  `setLiveSeekableRange`; `appendBuffer`, `abort`, `remove`, `changeType`,
  `mode` (segments or sequence), `timestampOffset`, `appendWindowStart` and
  `End`, `buffered`, `updating`; the segment parser loop, the initialization
  segment received algorithm, the coded frame processing algorithm
  (discontinuities, the append window, random access points, overlapping
  frames and their dependents), coded frame removal and eviction, and the
  events (`updatestart`, `update`, `updateend`, `error`, `abort`,
  `sourceopen`, `sourceended`, `sourceclose`, `addsourcebuffer`,
  `removesourcebuffer`). `isTypeSupported` answers only for what Genesis
  decodes: VP9 profile 0 at 8 bits and Opus, in WebM or MP4; AV1 once the
  AV1 decoder lands (a switch in `Support`).
- **Byte streams**: WebM (`webm.rs`, its own incremental reader, separate
  from `genesis-video`'s file reader) and fragmented MP4 (`mp4.rs`: `moov`,
  `mvex`/`trex`, `moof`/`traf`/`tfhd`/`tfdt`/`trun`, `mdat`, edit lists;
  `vp09` with `vpcC`, `av01` with `av1C`, `Opus` with `dOps`). Both read
  bytes as they come: frames are handed out as each arrives, whatever size
  the appends are.
- **Track buffers** (`track.rs`): frames grouped by GOP, so MSE's removals
  (a frame and everything depending on it) are cutting a GOP short; one
  shared block of bytes per batch of frames, not one allocation per frame.
  Playback reads them with a cursor from the random access point before a
  time, in decode order, carrying on at the next one if frames it was
  reading are replaced.
- **URLs** go through the same machinery: the element asks the host to
  fetch (`Task::Fetch`), and the bytes go into a MediaSource of its own, so
  a `.webm` (or fragmented `.mp4`) file plays with the same buffering and
  seeking. `wants_data()` tells the host when to stop reading for a while.

**Tested** on the build machine (`cargo test -p genesis-media --release`;
the media lives outside the repository, as for `video/`):

- A 20-second VP9 and Opus clip (made by `audio/tools/make_test_webm.py`)
  is cut into DASH-style streams by the tests themselves
  (`media/tests/common`): separate video and audio streams, segments
  starting at keyframes, Clusters of known and unknown size, and the same
  rewritten as fragmented MP4. Appended whole, a segment at a time, and in
  pieces of random sizes down to single bytes, every frame comes back with
  its bytes, keyframe flag and time; the events come in the specs' order;
  playback runs, waits where data runs out, resumes and ends.
- Seeking where nothing is buffered waits for the segment that has the time;
  `remove()` takes whole GOPs; sequence mode, `timestampOffset`, append
  windows (sound trimmed exactly at the window's start and end, with the
  frame before it kept as preroll; pictures from the first keyframe inside
  it), appending the same segments again (frames
  replaced, not doubled), a new initialization segment switching to 1080p
  mid-stream (`resize`), `changeType` from WebM to MP4, `abort()`, quota and
  eviction, `removeSourceBuffer`, reloading, the duration setter, live
  streams, errors (wrong codecs, a media segment first, damage).
- **Decoded through MSE**: the clip's 601 pictures and 963,528 samples,
  read from the track buffers in playback order and decoded with Genesis's
  VP9 and Opus decoders, are exactly what decoding the file directly gives,
  from both WebM and MP4 segments (the Opus pre-skip comes out right from
  WebM's CodecDelay and from MP4's edit list alike).
- **libvpx's VP9 vectors through MSE**: 328 of the 331 WebM vectors,
  appended in pieces and decoded in playback order, give every frame's MD5
  exactly as libvpx publishes. The other three can't start through MSE at
  all, and the test checks they fail in exactly the expected way:
  `vp90-2-15-fuzz-flicker` has a damaged cluster size (a block runs past
  it); `vp90-2-16-intra-only` has no block flagged as a keyframe, so there's
  no random access point to start from; `vp90-2-22-svc_1280x720_1` says its
  frames last 1 ms (DefaultDuration) when they're 33 ms apart, so every gap
  is a discontinuity, and it has only one keyframe.
- **Compared with Chrome**: `media/examples/segment.rs` writes the
  segments and a plain MSE test page; the Chromium in Claude's built-in
  browser played both the WebM and MP4 segments, and its numbers for the MP4
  ones (duration 20.0735 s, buffered and seekable 0 to 20.0735 s, 352x288)
  are the model's exactly (pinned in a test).
- **Chromium's own MSE test files** (`tests/chromium.rs`; ten files from
  `media/test/data` in Chromium's source, 568 KB, downloaded with the user's
  OK and checked against the Git hashes Chromium's tree lists), muxed by
  other tools than Genesis's, checked against what Chromium's own pipeline
  tests expect of them:
  - `bear-vp9.webm`, `bear-vp9-blockgroup.webm` and
    `bear-320x240-v_frag-vp9.mp4` buffer 0 to 2736 ms and `sfx-opus_frag.mp4`
    0 to 301 ms, as Chromium's tests expect, appended whole and in pieces
    down to 7 bytes.
  - The same VP9 stream in all three containers (SimpleBlocks, BlockGroups,
    fragmented MP4) gives the same 82 frames, byte for byte, decoding to the
    same pictures as the WebM file read directly; the same Opus packets come
    out of `bear-opus` and `opus-trimming-test` in WebM and MP4.
  - **Sound to the sample**: Chromium hashes a whole playthrough of
    `opus-trimming-test` (a 1.365 s pre-skip and end padding that leaves one
    sample of the last packet) and `bear-opus` with its AudioHash (sums of
    the samples in six buckets by sample index; one sample's shift moves it
    by 1.48). Genesis's output, decoded in fixed point where Chromium uses
    floating point, comes within 0.012 of Chromium's hashes for all four
    files (Chromium's own tolerance is 0.04).
  - The encrypted `bear-320x240-v_frag-vp9-cenc.mp4` is refused, saying so.
  - The preroll (the sound frame before the append window, decoded first and
    thrown away, as Chrome does) is checked against decoding from the start:
    starting mid-music, it cuts the first frame's error 37 times (16,314 in
    all against 613,117).

  Deliberately breaking any of several steps (removing overlapped frames,
  trimming sound at either end of the window, the preroll, the edit list,
  keeping eviction off the last append, discontinuity detection) makes the
  tests fail.

Known differences from Chrome, and gaps:

- WebM: Matroska's CodecDelay is taken off sound's timestamps, as the
  format says, so a clip's sound ends 6.5 ms earlier on the timeline than in
  Chrome, which keeps block times and drops the pre-skip in its decoder
  (20.0735 s against Chrome's 20.08 s for the test clip). What's heard is
  the same (the Chromium hashes above).
- Opus in MP4 without an edit list (Chromium's own `bear-opus.mp4` and
  `opus-trimming-test.mp4`, which its tests call broken): Chrome drops the
  pre-skip in its decoder regardless; here the timeline follows the
  container, so the pre-skip plays. Files that follow the Opus-in-ISOBMFF
  spec have the edit list.
- As Chrome and unlike the spec's letter: sound crossing either end of the
  append window is trimmed, not dropped, and the frame just before the
  window is kept as preroll.
- `networkState` goes to IDLE (with `progress` and `suspend`) at
  `endOfStream()`, as the spec says; Chrome leaves it at LOADING.
- Ready states follow buffered data (HAVE_ENOUGH_DATA with a second
  buffered ahead); Chrome's also wait for its decoders. The player can hold
  a seek until its decoder has the frame (phase 2).
- Not there: text tracks (WebVTT, in-band captions), `audioTracks` and
  `videoTracks` (Chrome hides them behind a flag too), MSE in workers,
  Encrypted Media Extensions (encrypted tracks are refused: Genesis has no
  DRM), the `stalled` event, `preload="metadata"` (fetches like `auto`),
  non-fragmented MP4 files (`<video src="x.mp4">` with the samples in
  `moov`), and the audio/text splice algorithms the spec left optional.
- Not tested yet: AV1 in MP4 and WebM (Chromium's `bear-av1.mp4`,
  `bear-av1-opus.mp4` and `bear-av1.webm`, 93 KB, once the AV1 decoder is
  there), and MP4 from YouTube itself.

`cargo run -p genesis-media --example msedump -- FILE` appends a file to a
MediaSource and lists what was buffered; `--example segment -- IN.webm DIR`
writes DASH-style segments and the test page.

## Phase 2: in Browser

**The script bindings** (`web/src/media.rs`): `HTMLMediaElement` (and
`HTMLVideoElement`, `HTMLAudioElement`, `new Audio()`), `MediaSource`,
`SourceBuffer`, `SourceBufferList`, `TimeRanges`, `MediaError`,
`URL.createObjectURL` for a MediaSource, `canPlayType`,
`MediaSource.isTypeSupported`, `getVideoPlaybackQuality()`, and
`requestFullscreen()`, `document.exitFullscreen()`,
`document.fullscreenElement` and `fullscreenchange`. Elements join the
model when a script has their object or the tree has them, and their
attributes (`src`, `<source>`s, `autoplay`, `loop`, `muted`, `controls`,
`preload`) are followed as the tree changes; after each script, event or
timer, the model's work runs and its events go to the page in order.
Appended bytes go straight from the engine's ArrayBuffers (`appendBuffer`
of a megabyte is a copy, not a million property reads; `fetch`'s
`arrayBuffer()` was changed to the same). Layout gives a `<video>` its
picture's size when CSS doesn't, and `<audio controls>` Chrome's 300 by 54
(`<audio>` without controls shows nothing).

**The player** (`programs/browser/src/player.rs`): for each media element,
pictures are decoded (VP9 or AV1) on a thread of its own, six ahead of the
position, from the model's track buffers (from the random access point
before the position, in decode order); the decoders spread tiles and loop
filtering over a pool of threads, as the Video app's do. Opus is decoded a
little ahead (300 ms) and queued to the sound card, at the element's volume,
and the card's clock leads the element's position (`Media::set_clock`), so
the picture follows the sound; once a track's sound runs out, the model's
own clock takes over. Seeks (the model counts them) start the decoders over
from the random access point before the target, and the sound from its
pre-roll. The picture is drawn letterboxed in the element's box, in its
layer of the page (so what the page puts over it stays over it). With
`controls`, Browser draws play or pause, the time, a bar with what's
buffered and where it is, mute and full screen; clicking the picture plays
or pauses. Full screen fills the window with the video; Esc leaves it.
`<video src>` is fetched as it arrives, through the loader's streaming
jobs, into the model.

**Checked** on the build machine (`cargo test -p genesis-web --test
media`): a page's script appends the test clip's segments through
`MediaSource` and plays it to the end, with the events, states, exceptions
and promises a script sees; `<video src>` asks for its fetch and plays what
it's fed; autoplay with sound needs the user; full screen's events; layout's
sizes.

**Checked in QEMU** (headless, the release build, with `tests/media-server.py`
serving the pages and media `examples/segment.rs` makes, at
`http://10.0.2.2:8078/`):

- `plain.html`, a `<video src>` (VP9 and Opus, `autoplay muted controls`):
  plays in real time with its controls (9.5 s in: 294 pictures shown, none
  dropped; Browser under 2% of the processor at 352x288), and ends at 20.07
  s with its events in the HTML spec's order (`loadstart`,
  `durationchange`, `loadedmetadata`, `loadeddata`, `canplay`, `play`,
  `playing`, `canplaythrough`, ..., `pause`, `ended`).
- `index.html`, an MSE page: the page's own script fetches the WebM
  segments (`fetch().arrayBuffer()`) and appends them, video and sound in
  two SourceBuffers; it plays to the end (duration 20.0735 s, as Chrome
  says for these segments).
- `sound.html`, unmuted: a click on the play control starts it (a user's
  gesture), a click halfway along the bar seeks, and it plays to the end;
  QEMU's recording of the sound card (`targetudio.wav`), checked with
  `audio/examples/wavcheck.rs`, is the clip's sound sample for sample,
  before the seek and from the seek's target (10.037 s) to the end (but
  for one of QEMU's own 2048-sample buffer drops, which happen on a busy
  host).
- The controls' full-screen button fills the window with the video and its
  controls; Esc leaves.

Not there yet in Browser: only one element's sound plays at a time;
posters aren't drawn; no captions (text tracks); full screen of an element
that isn't a video shows the video in it, not the element's own layout;
`<video src>` downloads front to back (seeking ahead waits for the download,
and nothing holds it back when the buffer is full); background tabs don't
play; keyboard controls for media (Space, arrows) aren't there.

## YouTube

The rule (the user's, and firm): Browser plays YouTube only by running
YouTube's own watch page and player scripts as served, as a browser does,
identifying itself honestly as Genesis's Browser. No forged or made-up
proof-of-origin tokens, no reverse-engineering or emulating YouTube's bot
checks outside of running its scripts, no pretending to be another browser,
no probing other YouTube clients for addresses. If YouTube refuses or limits
Genesis's Browser, that's reported, not worked around.

What YouTube's player needs from a browser, beyond this crate: a fast
JavaScript engine for megabytes of modern JavaScript, MSE (this crate), the
media element, `fetch` with binary and streamed bodies, typed arrays,
`MediaCapabilities` or `isTypeSupported` with sizes and frame rates (this
crate answers the latter), and its bot checks passing when run as they are.

**Tried, 2 Dec 2026** (QEMU, the release build, with Browser's honest user
agent: `GenesisOS/0.3`, and `Mozilla/5.0 (Genesis OS) Browser/0.3` to
scripts). Browser normally shows YouTube by reading its pages' data; **Alt+R**
on a YouTube page now loads it as served, YouTube's own page and scripts
run as a browser runs them. On `https://www.youtube.com/watch?v=jNQXAC9IVRw`:

- YouTube served Genesis's Browser its whole watch page (1.4 MB of HTML, 6
  style sheets, 10 scripts): no refusal, no "unsupported browser" page.
- The page stays blank. Its two main scripts, the player
  (`player_ias.vflset/.../base.js`) and the app (`ytmainappweb ...
  kevlar_base`), aren't loaded: each is over Browser's limit of 1 MB a
  script (`web/src/script.rs`). The smaller scripts that run stop on web
  APIs Browser doesn't have yet: `Image`, a canvas's `getContext`, the
  `performance` timing entries (`responseStart`), `document.initCustomEvent`,
  and an undefined constructor's `prototype`.
- An experiment with that limit raised to 16 MB (and scripts allowed 200
  million steps, a page a billion): Browser ran out of memory ("memory
  allocation of 40 bytes failed": a Genesis program may have 1 GiB) while
  loading and running those scripts, and closed. Where the memory went isn't
  pinned down yet; the experiment wasn't kept.

So the media side is ready for what YouTube's player asks of it (MSE,
`isTypeSupported`, the media element), but YouTube's own scripts don't get
that far: they need Browser to run multi-megabyte scripts within its memory,
and more of the web platform (pictures and canvases from scripts,
performance timing, older DOM event methods, and whatever comes next once
those run). Nothing here works around YouTube: there's nothing to report
from YouTube's side yet, since its player never started.
