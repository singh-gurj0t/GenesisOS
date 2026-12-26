# Writing an app

Apps are built on `genesis`, the library in `user/`, which wraps the
kernel's [system calls](architecture.md#system-calls).

- [A first app](#a-first-app)
- [What the library offers](#what-the-library-offers)
- [Apps with windows](#apps-with-windows)
- [The app toolkit](#the-app-toolkit)
- [Threads and SIMD](#threads-and-simd)

## A first app

Copy `programs/hello` to `programs/yourapp` and change `name` in its
`Cargo.toml`. `run.ps1` builds every folder in `programs/` and puts it in
`/boot/genesis/programs`, where `run yourapp` finds it. `run` also takes a
path, such as `run /data/yourapp.elf`.

```rust
#![no_std]
#![no_main]

genesis::entry!(main);

fn main() {
    genesis::println!("Hello!");
}
```

## What the library offers

The `genesis` library offers:

- `print!`, `println!`, `read_key`, `sleep`, `uptime_ms`, `yield_now`, `exit`
- `args()`: everything typed after the app's name
- `File::open`, `File::create` and `File::append`, with `read`,
  `read_full`, `size`, `seek` (a file opened for reading), `write_bytes`,
  `write!` and `close`; `read_file(path)` reads one whole. Relative paths
  start from the folder the app was started in. Files are read from the
  disk as they're read and written to it a megabyte or so at a time, so
  they can be bigger than memory (up to FAT's 4 GiB). A file being written
  becomes its new contents when it's closed (or dropped); until then
  anyone reading it sees it as it was. A file open in one app can't be
  deleted, replaced or moved by another meanwhile, and one being written
  can't be opened ("that file is open in a program").
- `list(path, buffer)`, `make_dir` and `delete`
- memory: apps can use `alloc`'s `Box`, `Vec` and `String` (add
  `extern crate alloc;`). Blocks of 256 KiB and up get pages of their own,
  which go back to the computer when they're freed (a few are kept for
  reuse, up to 16 MiB), and a big `Vec` that grows usually grows where it
  is. An app can have up to three quarters of the computer's memory, and
  the kernel keeps some for itself (1/32 of it, between 16 and 256 MiB),
  so an app that runs out gets an allocation failure rather than taking
  everything down
- `set_clipboard(text)` and `clipboard()`, shared by all apps
- `settings()` and `change_settings("accent=blue")`: the user's settings
  as `name=value` lines; `system_info()`: cores, memory, screen, sound
  card and network
- `audio::play(samples)`: plays 48 kHz stereo sound (16-bit samples, left
  and right interleaved), mixed with whatever else is playing;
  `audio::chime()` plays Genesis's chime
- `net::fetch("https://...")`: downloads a web page (headers and all), over
  HTTPS or plain HTTP, up to 8 MB
- `net::Stream`: a download read as it arrives, for big files and video:
  `Stream::open(url, headers)` or `Stream::range(url, start, end)` waits
  for the status and headers (`status()`, `header("content-range")`,
  `total_length()`), then `read(&mut buffer)` takes the body a piece at a
  time (0 at the end), or `read_timeout(&mut buffer, ms)` gives `None` if
  nothing came, so an app can go on drawing. Only what's read is
  downloaded (the kernel holds up to 1 MiB ahead, and the server waits),
  and the connection stays open for the app's next request to the same
  server, so one range after another needs no new connection or TLS
  handshake. `programs/streamtest` checks it against a server
  (`tests/stream-server.py` serves files with ranges)
- `account_info()`, `change_password(current, new)` and
  `rename_account(name)`: the user's account

Every call that can fail returns a `Result`, whose error explains the
problem in plain words, such as "that drive is read-only".

```rust
use core::fmt::Write;
use genesis::File;

let mut file = File::append("log.txt")?;
writeln!(file, "Started at {} ms", genesis::uptime_ms());
file.close()?; // saves it
```

Every app built on `genesis` carries an ELF note named "Genesis", which is
how the kernel tells it from a Linux program (which makes Linux's system
calls instead: see [Linux programs](architecture.md#linux-programs)).

`programs/wc`, `programs/journal` and `programs/tree` are short examples;
`programs/bigtest` checks big files and memory going back (see
[Testing](testing.md)).

## Apps with windows

`Window::new` opens a window on the desktop. The app draws into the
window's pixels, then calls `present` to show them. The desktop sends it
events: mouse clicks, moves and releases, keys, the mouse wheel, and
`Close` when the user closes the window.

```rust
use genesis::{Color, Event, Window};

let mut window = Window::new("Hello", 320, 200)?;
window.clear(Color(24, 28, 42));
window.draw_text(16, 16, "Click anywhere", Color::WHITE);
window.present();
loop {
    match window.next_event() {         // waits; poll_event() doesn't
        Event::MouseDown { x, y } => {
            window.fill_circle(x, y, 6, Color(239, 68, 68));
            window.present();
        }
        Event::Close => break,
        _ => {}
    }
}
```

Windows can draw rectangles (rounded too), outlines, smooth circles, thick
lines and text in Noto Sans (`draw_text`, or `draw_text_in` with a size
from `genesis::gui::fonts`), or write pixels directly (`0x00RRGGBB` each).
`programs/paint` handles the mouse and saves files; `programs/bounce`
animates. `set_title` changes the window's title, and `guard_close(true)`
makes the close button only send `Close`, so the app can ask before
closing.

A key comes as `Event::Key`: what it types (`code`), the modifier keys,
which key it is (`scancode`, Linux's number for it, as in
`genesis::gui::scancodes`), and whether it's held and repeating
(`repeat`). A game that needs to know which keys are held calls
`track_keys()`: then `Event::KeyUp` says when each comes up, and keys
that type nothing (Shift, Ctrl, F5) come as `Event::Key` with `code` 0
too. Bounce blows its balls about while an arrow key is held.

`set_resizable(min_width, min_height)` lets the user resize, snap and
maximize the window. When they do, the app gets `Event::Resize`: by then
the window's pixels already have the new size (`width()` and `height()`
say what it is), so the app just draws everything again and presents.
Until it does, the desktop keeps showing the old picture.

## The app toolkit

`genesis::ui` has ready-made controls in the desktop's style: buttons,
check boxes, one-line text fields, text areas (word wrap, selection, the
clipboard, undo), lists, tiles (for galleries), segmented choices and
dialogs. It's "immediate mode": whenever something happens, the app draws
its window again, calling the toolkit for each control, and each call says
what the user did. The colours follow the user's settings: `ui.palette()`
has them, and they update by themselves when the settings change.

```rust
use alloc::{format, string::String};
use genesis::ui::{Rect, Style, TextField, Ui};
use genesis::{Event, Window};

let mut ui = Ui::new(Window::new("Greeter", 420, 120)?);
let mut name = TextField::new("Your name");
let mut greeting = String::new();
loop {
    if ui.next_event() == Event::Close {
        break;
    }
    let colors = ui.palette();
    ui.clear(colors.layer);
    let field = ui.text_field(1, Rect::new(20, 20, 260, 36), &mut name);
    if ui.button(2, Rect::new(292, 20, 108, 36), "Greet", Style::Primary) || field.submitted {
        greeting = format!("Hello, {}!", name.text());
    }
    ui.label(20, 76, &greeting, colors.text);
    ui.present();
}
```

Each control takes a number of its own (its id), so the toolkit can tell
them apart. `programs/notes` is a fuller example: a toolbar, a text area, a
status bar, a list of files and a dialog.

## Threads and SIMD

An app can run code on several cores at once. Its threads share its
memory; each has its own stack (with unmapped memory below it, so an
overflow crashes the app instead of corrupting it) and its own registers,
vector ones included. A panic or `genesis::exit` in any thread ends the
whole app.

```rust
use genesis::sync::Mutex;
use genesis::thread;

static TOTAL: Mutex<u64> = Mutex::new(0);

let workers: Vec<_> = (0..thread::cores())
    .map(|i| thread::spawn(move || {
        *TOTAL.lock() += i as u64;
        i * 2
    }))
    .collect();
let doubled: Vec<usize> = workers.into_iter().map(|w| w.join()).collect();
```

`genesis::sync` also has `Condvar`, and the futexes they're built on
(`futex_wait`, `futex_wake`). An app may start 32 threads of its own.

For work that splits into independent parts, `thread::parallel(count,
&|i| ...)` runs part `i` for every `i` below `count` on all the cores at
once (the app's shared `thread::pool()`: a thread per core, started the
first time, with the caller working too) and returns once every part is
done. Parts that write should each write their own piece of a result
(a `Mutex` each, say). A part that itself calls `parallel`, or a second
thread calling it while the pool is busy, gets its parts run one after
another instead, so nothing waits on itself. Libraries that can't use
threads themselves take the pool as a `Run`: `genesis_image::decode_with`
(a JPEG's last stage in parallel), `genesis_pdf::render_with`, and the
video decoders' `set_pool`.

```rust
let rows: Vec<Mutex<Vec<u32>>> = (0..height).map(|_| Mutex::new(Vec::new())).collect();
thread::parallel(height, &|y| *rows[y].lock() = draw_row(y));
```

Apps use the processor's floating point and vector registers: they're
built for `x86_64-unknown-linux-gnu` (for its SSE2 code and its prebuilt
`core` and `alloc` only: they're `no_std` and nothing of Linux is in
them; see `.cargo/config.toml` and `run.ps1`), and the kernel keeps each
thread's registers. So `f32` and `f64` maths is the processor's own, the
compiler vectorises loops with SSE2, and `core::arch` intrinsics give real
vector code: wider ones (AVX2, SSE4.1) in `#[target_feature(enable =
"avx2")]` functions, called only when `genesis::cpu::has_avx2()` (or
`has_sse41()`...) says so. Assembly works too: an `extern "sysv64"`
function with `#[unsafe(naked)]` and `naked_asm!` may use every vector
register (all are caller-saved), and one that uses YMM registers should
end with `vzeroupper`, or the SSE code after it slows down.
`programs/simdtest` checks AVX2 on several threads against plain code, and
every YMM register surviving the thread being switched away.
