//! Cuts a WebM file into DASH-style streams for testing Media Source
//! Extensions in a browser: separate video and audio streams (WebM and
//! fragmented MP4), each an initialization segment and media segments
//! starting at the video's keyframes, plus `index.html`, a plain MSE player
//! that appends them and lists the events it sees.
//!
//!   cargo run -p genesis-media --example segment -- IN.webm OUT_DIR
//!
//! Then serve OUT_DIR (`python -I -m http.server 8000 --bind 127.0.0.1
//! --directory OUT_DIR`) and open http://10.0.2.2:8000/ in Genesis's
//! Browser under QEMU, or http://127.0.0.1:8000/ in Chrome to compare.

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;
use std::fmt::Write;
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: segment IN.webm OUT_DIR");
        std::process::exit(2);
    }
    let src = read_webm(&std::fs::read(&args[1]).expect("the input file"));
    let out = Path::new(&args[2]);
    std::fs::create_dir_all(out).expect("the output folder");
    let cuts = src.boundaries(2_000_000_000);
    let mut streams = Vec::new();
    for t in &src.tracks {
        let (kind, codec_webm, codec_mp4) = if t.video {
            ("video", "vp9", "vp09.00.10.08")
        } else {
            ("audio", "opus", "opus")
        };
        for (ext, content, stream) in [
            ("webm", format!("{kind}/webm; codecs=\"{codec_webm}\""), webm_stream(&src, &[t.number], &cuts, false)),
            ("mp4", format!("{kind}/mp4; codecs=\"{codec_mp4}\""), mp4_stream(&src, &[t.number], &cuts)),
        ] {
            let name = format!("{kind}-{ext}");
            std::fs::write(out.join(format!("{name}-init.{ext}")), &stream.init).unwrap();
            for (i, s) in stream.segments.iter().enumerate() {
                std::fs::write(out.join(format!("{name}-{i}.{ext}")), s).unwrap();
            }
            println!("{name}: {} segments ({content})", stream.segments.len());
            streams.push((name, ext, content, stream.segments.len()));
        }
    }
    // The page: ?f=webm (default) or ?f=mp4.
    let mut list = String::new();
    for (name, ext, content, count) in &streams {
        writeln!(list, "  {{ name: '{name}', ext: '{ext}', type: '{}', count: {count} }},", content.replace('\'', "\\'")).unwrap();
    }
    let page = PAGE.replace("STREAMS", &list);
    std::fs::write(out.join("index.html"), page).unwrap();
    println!("wrote {}", out.join("index.html").display());
}

const PAGE: &str = r#"<!doctype html>
<meta charset="utf-8">
<title>MSE test</title>
<style>
  body { font: 14px sans-serif; margin: 16px; }
  video { width: 640px; height: 360px; background: #000; }
  #log { white-space: pre-wrap; font: 12px monospace; }
</style>
<h1>Media Source Extensions test</h1>
<p><a href="?f=webm">WebM</a> · <a href="?f=mp4">MP4</a></p>
<video id="v" controls muted></video>
<p id="state"></p>
<div id="log"></div>
<script>
const all = [
STREAMS];
const format = new URLSearchParams(location.search).get('f') || 'webm';
const streams = all.filter(s => s.ext === format);
const v = document.getElementById('v');
const log = document.getElementById('log');
function say(s) { log.textContent += s + '\n'; }
for (const e of ['loadstart', 'durationchange', 'loadedmetadata', 'loadeddata', 'canplay',
                 'canplaythrough', 'play', 'playing', 'waiting', 'seeking', 'seeked', 'pause',
                 'ended', 'error', 'resize'])
  v.addEventListener(e, () => say('video: ' + e + ' t=' + v.currentTime.toFixed(3)));
setInterval(() => {
  const b = v.buffered, r = [];
  for (let i = 0; i < b.length; i++) r.push(b.start(i).toFixed(2) + '-' + b.end(i).toFixed(2));
  document.getElementById('state').textContent =
    'readyState ' + v.readyState + ', currentTime ' + v.currentTime.toFixed(2) +
    ', duration ' + v.duration + ', buffered ' + r.join(' ');
}, 250);
for (const s of streams)
  say(s.type + ': isTypeSupported ' + MediaSource.isTypeSupported(s.type));
const ms = new MediaSource();
ms.addEventListener('sourceopen', async () => {
  say('sourceopen');
  const buffers = streams.map(s => ms.addSourceBuffer(s.type));
  const done = sb => new Promise(r => sb.addEventListener('updateend', r, { once: true }));
  const get = async url => (await fetch(url)).arrayBuffer();
  for (let i = -1; i < Math.max(...streams.map(s => s.count)); i++) {
    for (let k = 0; k < streams.length; k++) {
      const s = streams[k];
      if (i >= s.count) continue;
      const url = s.name + '-' + (i < 0 ? 'init' : i) + '.' + s.ext;
      buffers[k].appendBuffer(await get(url));
      await done(buffers[k]);
      say('appended ' + url);
    }
    if (i === 0) v.play().then(() => say('play() resolved'), e => say('play() rejected: ' + e.name));
  }
  ms.endOfStream();
  say('endOfStream, duration ' + ms.duration);
});
v.src = URL.createObjectURL(ms);
</script>
"#;
