# Testing Genesis

Genesis is tested two ways: the parts without hardware in them run as
ordinary tests on the build machine, against other programs' results and
published test data; and the whole OS runs headless in QEMU, typing,
clicking and taking screenshots by itself.

- [Tests on the build machine](#tests-on-the-build-machine)
- [Trying real tables, servers and streams](#trying-real-tables-servers-and-streams)
- [Headless runs](#headless-runs)
- [Measuring the desktop's speed](#measuring-the-desktops-speed)
- [Test data and where it comes from](#test-data-and-where-it-comes-from)

## Tests on the build machine

Each of these crates is tested on the build machine (Windows, not Genesis)
with `cargo test`:

| Crate | Command | Checked against |
|---|---|---|
| [`text/`](text-and-fonts.md#the-text-engine) | `cargo test -p genesis-text --release` | Glyphs against FreeType's, shaping against HarfBuzz's, and Unicode's own conformance tests when the data is present |
| [`aml/`](architecture.md#aml) | `cargo test -p genesis-aml` | AML put together by hand |
| [`gfx/`](architecture.md#gfx) | `cargo test -p genesis-gfx` | Itself: the plain Rust and the SSE2 assembly must give exactly the same pixels |
| [`wifi/`](networking.md#how-its-built) | `cargo test -p genesis-wifi` | Python's crypto libraries, RFC 3394 and IEEE 802.11's examples, and the AX211's real files when they're in `firmware\iwlwifi` |
| [`power/`](architecture.md#inside-the-kernel) | `cargo test -p genesis-power` | Linux's APST rules (`nvme_configure_apst`), on made-up drives' power states |
| [`bluetooth/`](networking.md#bluetooth) | `cargo test -p genesis-bluetooth` | HCI's layouts, Intel's firmware format as Linux's `btintel.c` reads it, and the AX211's real files when they're in `firmware\ibt`; and the whole of Bluetooth above the controller against a simulated one, which notes every command the specification doesn't allow: finding, connecting, pairing (and the ways round it), typing and moving. `tests/broken.rs` sends it broken packets at random (`BLUETOOTH_ROUNDS=20` sends twenty times as many): nothing may panic, fill the memory, or type |
| `hid/` | `cargo test -p genesis-hid` | |
| [`gpu/`](architecture.md#graphics-the-gpu) | `cargo test -p genesis-gpu` | A simulated Gen12 GPU: registers that sleep without forcewake, a processor cache in front of memory (so a missing flush shows), a render engine and a blitter that load context images and run rings through 4-level page tables they hold on to until told not to, resets that must be asked for as the chip wants, its sleep between jobs, which must be set up in i915's order, keeps the registers' values or (told to) forgets them, the processor's power controller answering (or not) through its mailbox, a display that flips at its vertical blanks, interrupts that come, get lost or never end, and programs' batches gone over command by command; the layouts against i915's constants, every register each command writes against the list of those it may, and the render node's calls against its interface header |
| [`image/`](architecture.md#image) | `cargo test -p genesis-image` | Pillow's decoding of the same files (`image/testdata/make.py` and `make_webp.py` make them); the PNGs it writes must read back exactly, by Pillow too |
| [`svg/`](architecture.md#svg) | `cargo test -p genesis-svg --release` | Microsoft Edge's rendering of the same files (`svg/testdata`) |
| [`video/`](architecture.md#video) | `cargo test -p genesis-video --release` | All 341 of libvpx's VP9 test vectors (every frame's MD5 must match), and 808 damaged packets it must refuse without crashing |
| [`av1/`](architecture.md#av1) | `cargo test -p genesis-av1 --release` | libaom's 242 test vectors (every frame's MD5 must match) and, when present, the Argon conformance suite's 2,763 streams; damaged packets must be refused without crashing |
| [`audio/`](architecture.md#audio) | `cargo test -p genesis-audio --release` | The official Opus test vectors, with the RFC's own quality measure |
| [`media/`](architecture.md#media) | `cargo test -p genesis-media --release` | See [below](#media) |
| `calc/` | `cargo test -p genesis-calc` | |
| [`web/`](browser.md#how-its-built) | `cargo test -p genesis-web` | Microsoft Edge's layout of the same pages, also with Genesis's own fonts (`web/tests/layout`, recorded by `web/tests/edge.py`) |
| [`http/`](browser.md#how-its-built) | `cargo test -p genesis-http` | |
| [`tls/`](networking.md#https) | `cargo test -p genesis-tls` | Published test vectors, signatures made by Windows, and values from OpenSSL (`tls/src/testdata/tls12.py`) |
| [`js/`](browser.md#how-its-built) | `cargo test -p genesis-js` | lodash, Preact and React must give the same output as Node (`js/tests/libs`) |

### `tests/fat-rename`

Renames halfway through: `tests/fat-rename` takes the kernel's own
`fat.rs` and moves files (to a new name, another folder, onto another
file, onto one that's open) on a drive in memory whose power goes after
each write in turn, with any of the writes since the last `flush` on the
disk and any not, and one where each write in turn fails, alone or with all
after it. Both files' contents must be there every time, with a whole file
at the new name, and all as it was if the rename said it failed. The same
again for files with extended attributes, which may be lost then, but not
left with two files at once, or in part:

```powershell
cargo run --release --manifest-path tests/fat-rename/Cargo.toml
```

`fat-save`, beside it, does the same for saving: files written, added to,
changed in place, cut shorter and saved while open, on a drive that keeps
what it's told in a cache of its own and writes it in any order until it's
asked to flush, whose power goes after each write in turn. What was saved
must be there every time, whole: the file as it was, or as it is.

```powershell
cargo run --release --manifest-path tests/fat-rename/Cargo.toml --bin fat-save
```

`fat-starts` holds the kept first bytes of files (where a symbolic link
points, how big a sealed file is) to the drive: files are written, changed
in place, deleted, moved and swapped at random, and after each step every
one must hold what it should, read through the volume that did it and
through one opened just then; then the same with other threads reading all
the while. It counts the reads too: a second look at files nobody changed
reads nothing.

```powershell
cargo run --release --manifest-path tests/fat-rename/Cargo.toml --bin fat-starts
```

### `tests/fat-lookup`

Name lookups as before (since part 95): `tests/fat-lookup` takes the
kernel's own `fat.rs` and the lookup from before it compared names in
place (kept in the test), makes folders slot by slot (long names over
several slots, short names with each case flag, names differing only in
case, deleted slots, long names left without their short entry or with
parts missing, out of order or a wrong checksum, non-ASCII names and lone
surrogates, the volume label, a long name across a cluster's end, full
folders with no end, and random ones: 3,850 folders, 35,481 entries), and
asks each for every name in it, in other cases, near misses and names it
hasn't (452,972 in all). The entry found, or none, must be the same as
before, looked for in place and by the numbers kept for a folder's names,
its slots and first cluster too (which deleting, renaming, moving, replacing
and resizing use), and so must the whole listing:

```powershell
cargo run --release --manifest-path tests/fat-lookup/Cargo.toml
```

### `tests/heap`

The kernel's heap (Windows only): `tests/heap` is a program whose own heap
is the kernel's `heap.rs`. Twelve threads on four "cores" allocate, grow,
pass to each other and free 360,000 blocks of all sizes, while what the
cores keep and long free stretches are given back all the time. Every block
is filled when it's given out and looked at before it's freed, and memory
given back is really gone, so a block two have, or one used after it's
freed, ends the test. Nothing may be left in use at the end:

```powershell
cargo run --release --manifest-path tests/heap/Cargo.toml
```

### `tests/fat-space`

Finding free room: `tests/fat-space` takes the kernel's own `fat.rs` and
drives in memory. It saves a small file 200 times on a drive where a big
one comes right after it, and counts the reads (399; before the FAT's
full sectors were passed by, 91,380). Then it writes, replaces, adds to
and deletes files at random on FAT16 and FAT32 drives kept full or
nearly, with and without reads that fail, and looks at the FAT itself:
every file holds what was put in it, no cluster is in two files or in use
and marked free, none is lost (unless a read failed), and the drive is
only said to be full when it is. The sums it prints are of what's on the
drives: a change that isn't meant to choose other clusters leaves those
without failing reads as they were:

```powershell
cargo run --release --manifest-path tests/fat-space/Cargo.toml
```

### `tests/clock`

The clock: `tests/clock` takes the kernel's own `time.rs` and `rtc.rs` and
puts them on a computer that's made up, whose timers take from 1 to 4,000
microseconds to read, and which is held up now and then for up to 60 ms, as
a virtual machine on a busy or a slow PC is. The rate found for the cycle
counter must be within a hundredth at first, and measured again five
seconds later, as close as the timer's readings allow; and the time and the
date and time must be true, and never go back: also on four cores at once whose counters are
up to 100 ms apart, while the rate is set anew all the time; after a sleep
through which the counter stood still or began again; and with a clock chip
a little fast or slow. Each case is run five times, with other luck (half a
minute in all):

```powershell
cargo run --release --manifest-path tests/clock/Cargo.toml
```

### `media/`

Test clips cut into DASH-style segments (and rewritten as fragmented MP4)
are appended in pieces of every size and must give back every frame;
decoded through MSE they must match the clips decoded directly; 328 of
libvpx's 331 WebM vectors must give libvpx's MD5s through MSE (the other 3
can't start through MSE at all, and must fail in the expected way); and
Chromium's own MSE test files (fetched separately) must buffer what
Chromium's tests expect and play sound whose Chromium audio hash matches
theirs.

Inside Genesis, the kernel's `crypto.rs` checks SHA-256, HMAC and PBKDF2
against test vectors at every boot.

## Trying real tables, servers and streams

- `cargo run -p genesis-aml --example battery -- dsdt.aml` runs a PC's own
  ACPI tables (on Windows the DSDT is in the registry) with a pretend
  embedded controller. [`aml/`](architecture.md#aml) says how the Victus's
  went.
- `cargo run -p genesis-aml --example sleep -- dsdt.aml ssdt*.aml` says what
  the same tables say about sleeping: the sleep states (`\_S3_` and so on),
  the lid and which embedded controller event tells it, and the low-power S0
  idle device's `_DSM` functions. On the Victus: `\_S0_`, `\_S4_` and
  `\_S5_` only (no S3), the lid `\_SB.LID0` (told by `_Q8A`), and
  `\_SB.PEPD` with Intel's functions 0 to 6 and none of Microsoft's. (Each
  of Windows' copies is under HKEY_LOCAL_MACHINE\HARDWARE\ACPI, its bytes
  in the value 00000000.)
- `cargo run -p genesis-aml --example dgpu -- dsdt.aml ssdt*.aml` lists the
  PCI Express root ports with power resources (`_PR0`, `_PR3`) and what's
  under them, and `--trace=\_SB.PC00.PEG1._PS3` runs one of their methods
  on a pretend machine and shows every access it makes (`--read=` gives a
  read its value). On the Victus the NVIDIA chip is under `\_SB.PC00.PEG1`
  (00:01.0), whose power resource `PXP_` is in its `_PR0` and `_PR3`; its
  `_PS3` asks the link into L2/L3 Ready through the port's configuration
  space, and `PXP_`'s `_OFF` depends on the firmware's own variables, which
  only the laptop has.
- `cargo run -p genesis-tls --example get -- xkcd.com` tries the TLS client
  against a real server.
- `cargo run -p genesis-js --release --example test262`, driven by
  `js/tools/test262.py`, runs test262's language and built-in tests on the
  JavaScript engine (91% of those it runs pass: see
  [`js/`](browser.md#how-its-built)); `js/bench/RESULTS.md` has its speed.
- `programs/streamtest`, in Genesis, checks streaming downloads against a
  server (`tests/stream-server.py` serves files with ranges): see
  [Writing an app](writing-apps.md#what-the-library-offers).
- `programs/simdtest` checks AVX2 on several threads, and that every YMM
  register survives the thread being switched away: see [Threads and
  SIMD](writing-apps.md#threads-and-simd).
- `programs/bigtest`, in Genesis, checks files a piece at a time and memory
  going back: `bigtest write /data/big.bin 100` writes 100 MiB of a known
  pattern a mebibyte at a time and reads it back whole and at scattered
  places (`verify` and `append` too); `bigtest busy FILE` checks a file
  open in a program can't be deleted or replaced; `bigtest memory` checks
  big blocks go back to the computer, come back zero-filled and grow where
  they are; `bigtest race FILE` gives buffers back while another thread's
  system call reads into them, 150 times (a read whose buffer went first
  fails; the kernel goes on); `bigtest sealed FILE BYTES`
  checks an encrypted file is kept in 64 KiB pieces (turning encryption on
  can't be undone, so try that on a copy of the test disk). Each ends with
  `bigtest: PASS`.
  (The shell's own `memtest` checks the kernel's heap.)
- `programs/linuxtest` is a Linux program (no Genesis library, no Genesis
  note, Linux's system calls made directly): `linuxtest a "b c"` checks
  what Linux programs find on their stack at the start, that system calls
  keep their registers, thread-local storage, memory (`MAP_FIXED`,
  `mprotect`, holes, a 1 GiB reservation, pages given as they're touched,
  `madvise`, `mincore`), files, folders, both renamed while open (to read,
  to change, being written, mapped shared, with a file in it open) and what
  `rename` refuses, extended attributes (set on an open new file, listed,
  moved and gone with their file, a folder's, a link's), `fsync` and those
  like it (what they refuse, a file written on after it), symbolic links,
  the Linux folder, time (that it never goes back, for four threads on
  different cores telling each other the latest; that sleeps are as long as
  asked, by the processor's cycle counter; that the time of day keeps up),
  the terminal, futexes, and processes (`fork` with its memory its own, `wait4`,
  a pipe between two, `execve` of itself and of a program whose headers
  aren't in its first page, signal handlers and blocking, a
  child ended by a signal, SIGCHLD, a wait cut short by a signal, process
  groups, `vfork`, `poll`, a timer's SIGALRM), `statfs` and `flock`,
  sockets (TCP between two
  processes over the loopback, a refused connection, a connection made
  without waiting, UDP both ways, `socketpair`, `/etc/resolv.conf`),
  sockets between programs (a server named by a file and a child
  connecting to it, SO_PEERCRED, refused once closed and gone once
  removed, an abstract name, datagrams each whole, an open file passed to
  a child, pairs of packets and of datagrams), shared memory
  (`memfd_create` mapped twice and shared with a child, a private
  mapping, seals, 256 MiB made only as touched, `/dev/shm`), epoll (level
  and edge, with a signal mask), eventfd, timerfd, a pseudo-terminal (a
  line typed, raw mode, Ctrl+C to its session, EIO once closed),
  threads (two sharing memory, joined as `pthread_join` does, a futex
  between them, `tgkill` to one, `exit_group` from one, a process going on
  after its first thread ends, `fork` from a thread, `execve` with another
  running), locks a thread or a program leaves behind when it ends
  (`set_robust_list`: marked, and who waits woken), processor time (a busy
  200 ms and a slept one tell apart in every place it's told, a child's
  counted once it's waited for, two threads' added up), inotify (what's
  done to a file and a folder, in order; by another process, through `poll`,
  `epoll` and a read that waits), signals to a thread as soon as `clone`
  returns (100 times), and
  to a busy one (500 to one that only calculates,
  every register it uses as it was, and one its handler blocked coming as
  that returns), memory taken away from a thread's system call by another
  thread (a write waiting for room in a full pipe and in a half-full one,
  its buffer unmapped; a read waiting for a pipe, its buffer unmapped,
  made `PROT_NONE` or made read-only; 1 MiB read from `/dev/zero` and
  written to `/dev/null`, 300 times each, while another thread keeps
  unmapping and mapping again the buffer's last page), and ends with
  `linuxtest: PASS`. After it, the shell's `mem` says how many copies
  stopped short at memory taken away. For a real one,
  BusyBox's static x86-64 build (from busybox.net; kept outside the
  repository, in `%LOCALAPPDATA%\genesis-os\linux`) can be served to
  QEMU and fetched onto the test disk (`fetch http://10.0.2.2:8077/busybox
  /data/busybox`).
- The clock's error: `linuxtest clock 60` says the time, its own and by the
  cycle counter, before and after 15 seconds doing nothing, 60 with a busy
  thread on every core, and 30 with two on each, and how long sleeps of
  10 ms took meanwhile; then what asking for the time costs. QEMU hides how
  fast the counter goes, so the build machine's clock is what it's held
  against: note when each line reaches `serial.log`. In QEMU (512 MB, four
  processors, the laptop plugged in), while the first core's interrupts
  were what counted the time, 28 to 30% of it was lost, idle or busy. Since
  it goes by the cycle counter, in two runs of `linuxtest clock 20` (5, 20
  and 10 seconds: the full minute hasn't been measured since) it was within
  0.2% idle and with every core busy, and up to 0.7% ahead with two threads
  on each (over 10 seconds, as much as one line reaching the log 70 ms late
  makes); against the counter itself, 2 or 3 millionths off. Sleeps of 10 ms
  took on average:

  | | Idle | Every core busy | Two threads on each |
  |---|---|---|---|
  | Interrupts counted (one run) | 14.3 ms | 19.0 ms | 45.0 ms |
  | Cycle counter (two runs) | 11.3, 11.4 ms | 16.2, 15.1 ms | 48.3, 41.5 ms |

  Reading CLOCK_MONOTONIC took 265 and 264 ns on average (247 before),
  CLOCK_REALTIME 293 and 275 (268); `getpid`, to compare, 216 and 257 (256).
- How long starting programs takes: `ls /bin | wc -l` in BusyBox's shell, a
  loop of 60, then four loops of 30 at once, three times over, timed by
  when lines reach `serial.log`. No other VM running, in milliseconds a
  round (of all four loops together, where there are four):

  | | One loop | Four at once |
  |---|---|---|
  | Before the clock, saving and inotify changed | 59.3, 49.6, 58.7 | 65.2, 53.1, 59.4 |
  | The same kernel, ten hours later | 94.1, 84.1, 73.1 | 75.8, 70.6, 59.8 |
  | After | 41.0, 49.4, 38.7 | 54.1, 49.2, 42.0 |
  | After, with the changes to memory, Bluetooth, graphics and power too | 37.7, 37.4, 85.1 | 49.2, 54.8, 78.2 |

  So nothing shows it slower, but the PC alone makes that much of a
  difference: the same kernel's one loop took half as long again in its
  second run. A slow-down smaller than that wouldn't show here, and none of
  this says it's faster. (Why the last kernel's third time round took 1.5 to
  2.3 times as long as its others wasn't looked into.)
- What `fsync` promised, after the power goes: `linuxtest saved make` writes
  eleven files in as many ways (streamed, added to, changed in place, grown,
  cut short, through shared memory, with O_SYNC, moved over another), saves
  them and goes on writing without saving; then `@monitor quit` ends QEMU at
  once, nothing closed and nothing shut down. Started again,
  `linuxtest saved check` looks at each: what was saved must be there, whole,
  and what was written after mustn't be mixed in with it. It deletes them,
  and the hidden file the stop leaves of the one that was replaced while
  open: `linuxtest` itself fails where there is one. (QEMU's own cache
  is the PC's, which goes on: that a drive's is flushed first is what
  `fat-save` checks. `info blockstats` in the monitor counts the flushes.)
- What saving costs: `linuxtest saving 200` writes 200 small files, each
  closed and moved over another, without and with `fsync`, then changes a
  database of 256 KiB, 4 MiB and 32 MiB 200 times, as SQLite does (a
  journal, a page, `fsync` after each). Then a script changes `apk`'s
  database (a package of nothing added and deleted, no download), and packs,
  unpacks and copies a folder of 486 files (4.5 MB). One run of each kernel,
  no other VM running: one whose `fsync` did nothing, and one whose `fsync`
  writes, which has the changes to memory, Bluetooth, graphics and power too:

  | | `fsync` did nothing | `fsync` writes |
  |---|---|---|
  | A small file, no `fsync` | 2.9 ms | 3.4 ms |
  | A small file with `fsync`, onto one that's there | 4.4 ms | 4.3 ms |
  | A change to a database of 256 KiB | 2.8 ms | 5.1 ms |
  | ... of 4 MiB | 2.7 ms | 5.5 ms |
  | ... of 32 MiB | 3.5 ms | 9.4 ms |
  | `apk add`, three times | 0.63, 0.85, 0.57 s | 0.57, 0.56, 0.51 s |
  | `apk del`, three times | 0.78, 0.91, 0.35 s | 0.59, 0.55, 0.36 s |
  | `tar c`, `tar x`, `cp -r` | 0.49, 2.83, 1.55 s | 0.51, 2.66, 1.66 s |

  So a database's change costs 1.8 to 2.7 times what it did when nothing
  was saved, and the rest differs by no more than two runs do. Each change
  has the drive write out its cache twice more (the notes, then the file:
  1203 more flushes for the 600), at half a millisecond each here. A bigger
  file costs more because its chain of clusters is followed from the start,
  a sector of the FAT at a time. The kernel whose `fsync` did nothing took
  5.5 times as long for the small files, and 23 times for `tar x`, on a
  laptop on battery: compare only runs on mains. **Not measured**: any of
  this on a real drive, whose own flush may take much longer.
- What Genesis's own programs do to files, heard by a Linux one:
  `linuxtest watch &`, then in the shell a folder and a file whose names
  start with `told` are made, written, moved and deleted, `told-last` last;
  it says each as it hears it, and whether any was missing.
- Shared libraries: Alpine's mini root filesystem and Debian's `libc6`
  and `hello` packages (also kept outside the repository) are served the
  same way, the Debian ones repacked on the build machine as one tar of
  glibc's libraries and `hello`, with the `/lib64` link. On the test disk,
  BusyBox unpacks Alpine into `/data/linux` (made first: `mkdir
  /data/linux`; then `tar xzf /data/alpine.tar.gz -C /`), then Alpine's
  `apk info`, `/bin/ls`, `getconf` and
  `/lib/ld-musl-x86_64.so.1 --list /sbin/apk` run; Alpine's `tar` unpacks
  the glibc tar, and `/usr/bin/hello` and
  `/lib64/ld-linux-x86-64.so.2 --list /usr/bin/hello` run.
- Processes and the terminal: typed into Alpine's `sh` on the test disk
  (`-Type` steps, Esc and Ctrl+C as `@key esc` and `@key ctrl-c`): pipes,
  a loop, a `#!` script, `sleep 4 &` and `wait`, `tar czf` then `tar xzf`,
  `yes | head -3` (SIGPIPE), `ps`, `sleep 30` stopped by Ctrl+C, and
  screenshots of `vi` (typing a line, `:wq`), `less` and `top`.
- The network, from Alpine's `sh`: `nslookup` (QEMU's name server), `wget`
  of the static BusyBox from the build machine's server on 8077 (its hash
  checked), and `apk update` then `apk add nano` from Alpine's servers
  (the downloads OK'd beforehand), then `nano` (typing, Ctrl+O, Ctrl+X).
- Sockets between real programs: in `sh`, `syslogd -n -O
  /tmp/messages.txt &`, `ls -l /dev/log` (an `s`), `logger -t genesis
  hello`, `kill %1`, then `cat /tmp/messages.txt` has the messages.
- Windows: `waylandtest 40` (a Wayland program of Genesis's own) checks
  the server as it goes (the registry, shared memory, a window configured,
  its first picture shown, 60 frames each drawn as the last is shown) and
  keeps its window up for a screenshot; `mem` before and after is the
  same (its shared memory went back). `waylandtest keys Hello` checks the
  keymap and xdg-decoration, then waits for `Hello` and Enter typed in its
  window (run.ps1 types it), the mouse moved onto it with a click
  (`@move -560 -200`, `@click`), and the wheel (`@wheel 1`).
- `waylandtest` also puts a half-clear square over its window (a
  subsurface: a screenshot shows it), and copies text and pastes it back
  through Genesis's clipboard; then `foot`, with Ctrl+Shift+V
  (`@key ctrl-shift-v`), pastes that same text into its shell, and
  `sleep 30` there stops at Ctrl+C. `trace wayland` in Genesis's shell
  logs the Wayland messages (how a lost key was found).
- Menus: `waylandtest` opens one at its window's bottom right where it
  doesn't fit, and checks it was flipped up and left, to (340, 220) (a
  screenshot shows it drawn). `waylandtest keys` opens one where the
  mouse is, holding the keyboard; the keyboard must go to it, and a click
  in the window outside it (`@move -30 -30`, `@click`) must close it.
- A GTK 3 program (its download OK'd beforehand: `apk add galculator`,
  48 packages): `galculator`, then `6*7` and Enter (42), Ctrl+C, a click
  on View (its menu, a screenshot), Esc, Help and About (a dialog with
  its icon: glycin decoding it), Esc, Alt+F4; then `foot` and
  Ctrl+Shift+V pastes the 42 into its shell. `gdk-pixbuf-pixdata` on a
  small PNG checks image loading alone. `linuxtest` checks files opened
  to change, written into again, and replaced while open; /proc/self/fd;
  close_range; and PR_SET_PDEATHSIG. `trace` shows the paths calls name,
  and takes a program's whole name (it matches the first 15 letters).
- Files open in several programs, and locks (`linuxtest`'s `sharing.rs`): a
  file being written read by another opening, and changed by a third; one
  open to read changed, then written anew, by another process; its number
  (`fstat`) the same for all; one opened only to read refused writing, and
  one only to write refused reading; 200 lines each added by two processes
  at once (O_APPEND), none lost; deleted while open, a new file taking its
  name. Renames: of a file another process reads and writes, to another name
  and another folder; onto one another process has open (which keeps the old
  one); of a file that's locked, or mapped shared; refused ones, which
  change nothing; and 300 saves by renaming a new file onto the old one
  while another process opens it over and over, and must find a whole file
  each time. Files changed through their memory (mapped shared), which is
  let go of, then renamed, deleted or replaced before they're closed: what
  was written is in the file, and not in a new one with its old name; and
  one written anew by its name while it's still mapped. Programs at the
  same files at the same moment, a hundred times or more each: two writing past
  the end of a mapped file, links replaced while files are opened through
  them, three taking turns with a lock file, a file moved to a name (or only
  if it's free) while another process makes one there, and a file saved and
  replaced while another process reads it (`linuxtest races 10` does only
  these, ten times as many of each: some mishaps are rare enough to need
  it). A program that's open to write isn't run (ETXTBSY), and a file just
  made can be mapped private. Locks: `fcntl`'s,
  from another process (refused, told who holds it, waiting for it, a signal
  ending the wait, or not (SA_RESTART), let go of when any descriptor is
  closed or the process ends), an opening's (F_OFD_SETLK) and `flock`; two
  that read, both asking to write; one to write made one to read, which who
  waits to read is told; and a program killed while its threads
  wait for a lock, which none of them has after that (60 times; `linuxtest
  killed 3000` does only this, that often).
- Genesis's `copy` while a Linux program saves what it copies: `linuxtest
  saves &` in the terminal saves a file of 8 MiB again and again; meanwhile
  `copy /data/linuxtest-saves /data/linuxtest-copy-01`, `-02` and so on
  (or `.../big.bin` alone); then `linuxtest copies 14` stops it, looks at 14
  copies, and says how many are one version, whole.
- `linuxtest full`: with the drive filled (all of it, so not part of the
  rest), a file that can't be saved when another opens it, or it's renamed:
  both the one that asks and the writer's `close` hear it, and the files are
  as they were.
- What a big program asks for (`sharing.rs` too): 400 threads at once in one
  process, all woken by one call, and the memory each takes of the
  computer's; the time of day never stepping back over 2.3 seconds; and a
  child's memory read and written by its parent (`process_vm_readv`,
  `process_vm_writev`), refused where the child couldn't itself.
- Many threads in the kernel at once: one thread looks a file up for a
  second, then 100 do, and all together must do at least a third of what
  the one did (`linuxtest crowd 3` does only this, three times). Before
  [waiting for a lock](architecture.md#waiting-for-a-lock) let others run,
  they did an eighth to a fiftieth; now they do three quarters of it to
  half as much again.
- A big Windows program, by hand, with Wine installed: Google's Chrome for
  Testing (a zip, no installer) unpacked on the data disk. `wine
  chrome.exe --version` first, then `--headless=new --dump-dom` with the
  address of a page of your own, then `--screenshot`, then without
  `--headless`. It needs the options, and has the limits, that
  [Limits](limits.md) says; `WINEDEBUG=+file` or `+module` in the same shell
  shows why Wine stops, `WAYLAND_DEBUG=1` what its windows ask for.
- Wake-ups: `linuxtest wakeups N C` runs C copies at once (processes of
  their own) of N rounds each of a futex passed between two threads, an
  eventfd heard in epoll and armed again by another thread, the same
  with poll, and two processes talking over a socket pair with an epoll
  thread and a reader each; every wait is at most two seconds, and one
  that runs out after what it waited for happened counts as lost. Plain
  `linuxtest` runs two copies of 300 rounds. `trace a,b,c` traces several
  programs at once; traced in full, a call that may wait is also noted as
  it starts ("waits..."), so a thread's last line says where it's stuck,
  and the descriptors a pipe, a socket pair or a message hand back are
  shown (`-> [0, 13]`): how the GTK stall was found.
- Real Wayland programs (their downloads OK'd beforehand): `apk add wev`,
  then `wev` in `sh`, with `Hi` typed in its window, the mouse, the wheel
  and Alt+F4 (its log shows each key as libxkbcommon read it). `apk add
  foot`, Genesis's `NotoSansMono.ttf` fetched from the build machine's
  server into `/usr/share/fonts/noto`, then `foot`, a command typed in it
  (plain, and coloured with `printf`), a screenshot, and Alt+F4.
- Windows programs through Wine (its download OK'd beforehand: `apk add
  wine`, about 240 MB; 93 packages on a fresh test disk), with
  `-Memory 2G`: in `sh`, `export WINEDLLOVERRIDES="mscoree,mshtml="`
  first (a new prefix otherwise offers to download Wine Mono, and a
  typed Enter would say yes), then `time wine cmd /c echo hello from
  Windows` (five minutes the first time, as it makes `/data/.wine`;
  5.5 seconds after), `wine notepad &` (a screenshot shows its window)
  and Alt+F4. `linuxtest` checks names with `:` and `?` (a link named
  `c:`, as Wine's drives), faults going to handlers (SIGSEGV on an
  alternate stack with its address, `int3`), ARCH_SET_GS, a file mapped
  shared and writable (a child sees what's written; the file has it
  after), shared memory mapped private following others' writes until
  it writes, and a thread's `read` arriving while another forks;
  `waylandtest` a viewport (its square's top-left quarter at twice the
  size: a screenshot shows a 192-pixel square). `trace` shows `mmap`'s
  descriptor and offset too. With `+loaddll,+timestamp,+pid` in
  `WINEDEBUG`, Wine's log says when each process loaded what: how the
  stalls were told from slowness (a full `trace` of Wine slows it to a
  crawl, the serial port taking every line).
- Windows' own title bars (part 84), with `-Memory 2G`: after `wine
  notepad &` (about three minutes the first time in QEMU), a screenshot
  shows one title bar, Windows'. Its caption pressed (`@down`), dragged
  (`@move 200 100`) and let go (`@up`) moves the window; its maximize
  button fills the work area and its restore button puts it back; its
  bottom-right corner dragged (`@move -200 -150`) resizes it; its X
  closes it, and so does Alt+F4. `waylandtest`, which makes no
  decoration object, has no title bar of Genesis's (a screenshot),
  checks that `set_maximized` and `unset_maximized` are answered with
  the work area's size and its own, and closes on Alt+F4;
  `waylandtest keys` (xdg-decoration),
  `foot` (the same) and `galculator` (KDE's server-decoration) keep
  Genesis's title bars. On a busy host Wine can give up waiting for its
  explorer ("The explorer process failed to start"): `wineserver -p`
  and a `wine cmd /c echo` first let it start.
- Keys held: `@hold name ms` holds a key down (later key steps wait
  behind it, mouse steps don't, so `@monitor sendkey right 9000` then a
  click moves focus with the key still down). `waylandtest keys Hello`
  also checks each key goes down, then comes up, and `repeat_info`. In
  `sh`, under `trace keys` (each key a Wayland program hears, with its
  time): `wev`, with `@hold a 10000` (down, then up), `@hold shift-b 800`
  (Shift's modifiers around B), and Alt held while a click moves focus
  to Task Manager (wev hears Alt come up, then leave; back, no keys
  held); `foot`, with `cat > /tmp/held5` and `@hold a 25000` (it repeats
  the key: 301 of them for the 10.7 s between its down and up, where
  `repeat_info` makes it 306); Bounce shows "blowing →" while an arrow
  is held, and stops when a click moves focus away; Notes types as
  before. (The guest's clock ran slow and unevenly in headless runs then,
  so counts were checked against `trace keys`' times, not real seconds.)
- Sound (Linux's, ALSA's): `linuxtest` checks the control device (the
  card, its one stream, none to record), a stream's version and name,
  the status page refused (ENXIO, so alsa-lib uses SYNC_PTR), parameters
  narrowed by Linux's rules (HW_REFINE: a buffer worked out from its
  periods, a time from a rate, three channels refused) and fixed
  (HW_PARAMS), SW_PARAMS, PREPARE, WRITEI_FRAMES, REWIND, FORWARD,
  START, poll, DRAIN (EAGAIN when it mustn't wait), a stream run dry
  (XRUN, then EPIPE), one written through its mapped buffer, two at
  once, and a request sign-extended as musl passes it; it plays silence.
  `linuxtest tone RATE s16|s32|float CHANNELS MS` plays a 1 kHz tone at
  half loudness; in a headless run, QEMU's `target\audio.wav` then has
  it at 48 kHz (a scratch script finds each tone, its pitch, how much of
  it is the tone, and steps in its phase: one of 1024 frames is QEMU
  dropping its buffer). With alsa-utils (its download OK'd beforehand:
  `apk add alsa-utils`, 8 packages, 2.4 MiB), in `sh`: `aplay -l` lists
  the card, `speaker-test -t sine -l 1` plays 440 Hz for three seconds,
  and `aplay` plays WAVs fetched from the build machine (a server on a
  port no other session uses: 8091 was taken): 44.1 kHz 16-bit stereo,
  and 11.025 kHz 8-bit mono, which alsa-lib's `plug` converts and writes
  into the mapped buffer (`aplay -v` shows it). Wine (`-Memory 2G`, with
  `WINEDEBUG=warn+alsa,warn+mmdevapi`): a 3 KB Windows program built on
  the build machine (no C runtime, kept outside the repository) plays
  the 44.1 kHz WAV with `PlaySoundW`, through winmm, mmdevapi and
  winealsa (`wine /tmp/playsound.exe` says "played", and the tone is in
  `audio.wav`); libpulse, tried first, gives up quietly. `linuxtest`
  checks FUTEX_LOCK_PI says EOPNOTSUPP.
- Real Windows programs (their downloads OK'd beforehand, kept outside
  the repository in `%LOCALAPPDATA%\genesis-os\windows`, served to QEMU
  with `python -I -m http.server 8091 --bind 127.0.0.1 --directory`
  that folder): typed keys can be lost while Wine is busy, so each test
  is a shell script in that folder's `t`, fetched and run with one typed
  line (`wget -q -O /tmp/w/x.sh http://10.0.2.2:8091/t/x.sh && sh
  /tmp/w/x.sh`). A script first starts a `wine cmd` that lives on
  (`sleep 100000 | wine cmd > /dev/null 2>&1 &`) and Wine's desktop
  (`wine rundll32 user32.dll,GetDesktopWindow`): Wine's background
  processes then keep only `/dev/null` open, not the files a test
  writes its output into, and a program's first window doesn't wait for
  the desktop. 7-Zip 26.06: its installer with `/S` (it goes into
  `C:\Program Files\7-Zip`), then `7z.exe` makes a 7z archive of a
  folder with a 9.8 MB file (1.3 MB, in 4.5 seconds), lists, tests and
  unpacks it (`diff -r` finds no difference) and makes a zip (BusyBox's
  `unzip -l` lists it); `7zFM.exe` shows a folder, closed by Alt+F4.
  Notepad++ 8.9.9.1 portable, unpacked by `7z.exe`: opened on a file,
  typed into (Shift making capitals), saved with Ctrl+S, closed by
  Alt+F4; `od -c` shows the file as typed. PuTTY 0.85: `putty.exe -raw
  10.0.2.2 -P 8091 -sessionlog putty.log`, a request typed into its
  window, and the server's answer in the log. `WINEDEBUG=+seh,+module`
  shows a DLL's sections as mapped and where a fault was (how 7z.dll's
  start-up was found running into zeros); `+relay` on one program shows
  its last calls before a hang. QEMU's monitor `log cpu_reset` (`@monitor
  logfile ...` first) records the processor's state if Genesis resets.
  `linuxtest` checks a 3 MiB write, read and pread each whole in one
  call, `fstat`'s time, 1000 descriptors at once, and
  `/sys/devices/system/cpu/online`.
- The page cache (since part 96): `linuxtest` checks a 4 MiB file mapped
  by two processes, read in once by the first and shared by the second
  (taking next to no memory: it ends with how much, in 16 KiB units, as
  its exit code), a private mapping showing a later write through a
  descriptor but not the page it wrote itself, a file opened to read and
  mapped shared refusing `PROT_WRITE` (EACCES), and a mapped file
  replaced by `rename`: the mapping keeps the old one, pages not touched
  yet too, and the hidden `.genesis-replaced-N` goes once it's unmapped;
  a mapped file moved by `rename`: its mapping reads it where it went,
  pages not touched yet too, while a new file at its old name maps as
  itself (the cache follows the file, not its name);
  and memory running short: 64 MiB of a file cached, then a child and
  linuxtest itself touching all the memory there is but the kernel's
  reserve, and 32 MiB more, which only fits if the cache gives pages
  back (at 512 MiB: 64 MiB cached, 28 MiB left after 390 MiB taken).
  `mem` and `grep Cached /proc/meminfo` say how big the cache is. Its
  figures (QEMU, `-Memory 2G`), taken by a watcher on the build machine
  noting when each line reaches `serial.log` (the guest's clock ran
  slow then, so `time` in the guest said less): a new Wine prefix (`rm -rf
  /data/.wine; time wine cmd /c echo hi`), `wine cmd` again, `wine
  notepad &` until its window's first picture (`wayland: shown PID WxH`
  on the serial port), `foot &` likewise, and Wine's memory from
  `/proc/*/status` (`VmRSS`) and Task Manager. Nothing may be typed
  while `wine` runs in the foreground: its console reads the terminal,
  and swallows what's typed ahead. Comparisons are fairest in one boot:
  a test kernel (outside the repository) added `/proc/cacheoff` and
  `/proc/cacheon`, which switch the cache (off, files are copied whole
  as before) and empty it, and `/proc/diag`, which prints counters
  (system calls, faults, the FAT volume lock's holds and waits, the
  kernel heap's allocations and lock waits, in the cycle counter's host
  time), so prefixes were made off, on, on, off in one boot, the
  counters read in the same typed line as the `wine` command.
- Equal pages (`linuxtest`'s `merging.rs`): pages that two processes have
  the same become one (the counts in `/sys/kernel/mm/ksm` go up, free
  memory too), and stay as they were for the other after a write from
  either, by the program or by a system call; then for four seconds
  threads write, unmap, protect and fork while the merging runs flat out,
  each page's contents checked after every write (`linuxtest merge
  SECONDS` for longer).
- Shared memory with no name: `MAP_SHARED|MAP_ANONYMOUS` written by a
  child and a grandchild and seen by the parent, a private mapping beside
  it not, a futex in it waking another process, and its memory free again
  once all are gone (`linuxtest shared` does only the shared memory).
- Memory running out (`oom.rs`): three children in turn take more than
  there is, by touching it, by system calls filling it, and as shared
  memory; each ends by SIGKILL, the terminal says which and why, and
  another child, which holds a quarter of what was free, goes on with it
  unchanged. Then one alone, which comes to the most that one may have
  (`linuxtest oom N` for N times).
- .NET programs, the same way (`-Memory 2G`, but with
  `WINEDLLOVERRIDES="mshtml="`, or none runs): Wine Mono first
  (`wine msiexec /i wine-mono-11.3.0-x86.msi /qn`, its download OK'd
  beforehand and its SHA-256 the one in Wine's `addons.c`), then
  `tests/dotnet`'s two programs, built on the build machine with the C#
  compiler Windows has (how is at the top of each). `console.cs` checks
  files, exceptions (the processor's own too), threads, and the garbage
  collector while other threads calculate, and ends with PASS or FAIL.
  `window.cs` is a Windows Forms window: a name typed, Enter or a click
  on Greet, Tab and Space to tick Loudly, Alt+G, and Alt+F4 to close;
  it writes what happened, and when, to `window.log`. The same two built
  for .NET 10 (`dotnet build`, self-contained for `win-x64`, without
  `InvariantGlobalization`, which Windows Forms can't do with) need no
  Mono: the window works, the console stops for good at the garbage
  collector's busy threads ([the limits](limits.md) say why). Time them
  by the build machine's clock (have the script fetch an address from a
  server there at each step, and log when): the guest's ran slow when
  it was idle, before it went by the cycle counter. With Mono, five runs of each, the build machine about half
  busy: the console 9.3 seconds in all (9.1 to 10.1), its first line
  after 4.1 (3.0 to 4.5), and 73 MiB; the window shown after 4.8 seconds
  (4.7 to 5.9) with Wine's desktop up already, 8.8 (8.0 to 13) without,
  and 86 MiB; `wine cmd /c rem`, for comparison, 2.7 seconds (15 for the
  first Windows program since Genesis started). With three VMs running
  and the build machine short of memory, that has taken 60.
- 3D, drawn by the processor (Alpine's Mesa, its llvmpipe, on the test
  disk with Wine): `python tests\3d\build.py` (from PowerShell; Git
  Bash turns `/NODEFAULTLIB` into a path) builds three test programs with
  Rust alone: `gltest`, a Linux program linked to Alpine's musl, libEGL
  and libwayland against stand-in libraries made with the real ones'
  names, and two Windows programs with no C runtime, `wgltest.exe`
  (WGL) and `d3d9test.exe` (Direct3D 9). `tests\3d\checks.ps1 -Out
  folder` (on a release build, 2 GiB) serves them to QEMU and runs, in
  `sh`, `gltest` off screen (EGL's surfaceless platform) and in a
  Wayland window, at 640 x 480 and 1280 x 720, with one cube or 400,
  then each Windows one under Wine with one cube and 400 (Wine's
  desktop started first). Each says how many frames a second it drew,
  timed by the cycle counter at `CYCLE_MHZ` (QEMU hides the CPUID leaves
  that give its rate, and the guest's clock ran slow); `gltest` and
  `wgltest` also check a pixel is the cube's. The host's processor load
  goes into `host-load.csv`, as other sessions' builds and VMs skew the
  rates.
- What a Linux program asks Genesis for: `trace NAME` in Genesis's shell
  sends its system calls (with how long each took) to the serial port as
  it makes them, `trace NAME 20` those taking 20 ms or more; `trace off`
  stops. How `apk`'s slow installs and `foot`'s needs were found.
- Threads in a real program: `apk add xz` (OK'd beforehand), then
  `xz -T0 -1 -vv` compresses an 8 MB file with four threads in QEMU (its
  bigger presets need more memory than a 512 MB guest lets it use for
  more than one) and `xz -d` gives back the same hash.
- The Bluetooth panel, which QEMU has no controller for: `bluetooth
  simulate` in the terminal turns it on with a simulated controller, which
  has a keyboard that takes a number, one that compares, one that can't be
  checked, a mouse and a phone around it. In the panel, each is paired in
  its own way; `bluetooth type`, given before the panel's opened, has the
  number typed once it's asked for, `bluetooth type echo hello` then types
  that into the terminal, and
  `bluetooth move 100 50` moves the pointer with the mouse. Screenshots of
  each step are looked at.

## Headless runs

`.\run.ps1 -Headless` boots without a window; it prints the serial log and
saves a screenshot. `.\run.ps1 -Headless -Type help,"run hello"` does the
same, typing these commands into the OS first.
Several can run at once (from different worktrees, say): each types
through QEMU's monitor on port 55555, or the next free port.

For automated tests, `-Type` also takes these steps. A screenshot is saved
as `target\name.png`.

- mouse: `@move dx dy`, `@click`, `@doubleclick`, `@down`, `@up`,
  `@wheel n`
- keys: `@key name`, using QEMU's key names such as `pgup` or `alt-tab`
  (each held a tenth of a second), and `@hold name ms`, held that long
- screenshots: `@shot name`
- pauses: `@wait seconds`, or `@until seconds text`, which goes on as soon
  as a line of the serial log matches `text` (a regular expression), or
  after that many seconds: `target\until.log` then says it never came
- QEMU monitor commands: `@monitor command` (the replies go to
  `target\monitor.log`)

Headless runs record the sound to `target\audio.wav`, and use a data disk
of their own (`target\test-data.img`, or `-TestDisk`'s name, made 4 GiB,
as Wine needs the room;
format it with `format sata1` at its first boot), so tests never touch
your account or files. `-Memory 2G` gives the virtual PC 2 GiB rather than
512 MiB (Wine's processes need more). Tests that sign in use the account in `tests/test-account.txt`, which
only ever exists on that test disk. That file isn't in the repository: on a
fresh copy, make the account at the test disk's first boot and write its
name and password there.

If the OS shuts down or restarts during a test, QEMU closes and the test
ends there.

## Trying a site's scripts on the build machine

`cargo run -p genesis-web --release --example sitecheck -- <folder> <address>` runs
a saved page (`index.html`, with its scripts and modules under the same
paths as on the site) through Browser's script engine and DOM, and prints
what the scripts logged and the body they left: quicker than QEMU for
finding what a site needs, and a panic comes with a backtrace.

## Measuring the desktop's speed

`.\tests\frames-bench.ps1` measures four everyday situations headless, and
`frames` and `gfxbench` in the terminal measure the desktop's drawing: see
[Smooth drawing](architecture.md#smooth-drawing) for what they show and the
figures so far.

## Measuring what idling costs

`.\tests\idle-bench.ps1` signs in, leaves the desktop alone and prints what
`wakeups 20` counted: how often the cores went to sleep, and which threads
ran (`-Usb` adds a USB keyboard and mouse, `-Before 'browser'` opens
something first). It also says how much of this PC's time QEMU took for it.
What to look for is a thread with many turns that has nothing to do.

What it came to in QEMU (512 MB, four processors), before the cores slept
without a tick and threads waited for a bell, and after: how much of one of
the laptop's processors QEMU took over 30 to 47 seconds, and how often
Windows switched to its threads, which wait while the guest's processors
sleep. The desktop was measured with the laptop plugged in, the page (with a
clock a script changes every second) and the music (an MP3) on battery; one
run of each:

| | Before | After |
|---|---|---|
| The desktop left alone | 14 to 16%, 1,920 to 2,014 a second | 4 to 6%, 566 to 603 a second |
| A page open in Browser | 22%, 1,982 a second | 8%, 589 a second |
| Music playing | 30%, 1,846 a second | 7%, 276 a second |

Of what's left, 100 a second are the network thread's looks at QEMU's
network card, which doesn't interrupt Genesis. How many watts any of it
saves on the laptop **hasn't been measured yet**.

## Measuring how long programs take to start

BusyBox's `sh` starts two programs a round, one loop alone and then four at
once, with the times taken by this PC's clock as each `echo` reaches the
serial log:

```sh
s() { n=0; while [ $n -lt $1 ]; do n=$((n+1)); ls /bin | wc -l > /dev/null; done; }
echo one; s 3000; echo four; for i in 1 2 3 4; do s 1500 & done; wait; echo over
```

Leave errors on the screen, and first count what the rounds print
(`ls /bin | wc -l` into a file, then `sort | uniq -c`): a loop whose
programs fail is quick too.

In QEMU (512 MB, four processors, the laptop plugged in), before what's
under [Starting programs](architecture.md#starting-programs-one-core-or-four)
and after: three runs of each, in turn, each timed three times. It's the
middle of those nine, with the quickest and the slowest, in ms a round:

| | Before | After |
|---|---|---|
| One loop | 37.7 (34.4 to 49.4) | 0.76 (0.69 to 0.87) |
| Four at once | 42.7 (37.3 to 50.1) | 0.32 (0.26 to 0.35) |

So four loops get through 2.4 times as many rounds a second as one, where
they got through fewer. These are programs and folders used a moment ago:
the first start of a program still waits for the drive. Reading a drive's
registers is slow in a virtual machine, so the laptop should gain less; it
**hasn't been measured there yet**.

## Measuring the drives' speed

`diskbench /data 32` in the terminal writes a 32 MB file in a folder on a
GENESIS drive (16 MB if no size is given, at most 256), reads it back,
checks every byte, says how fast each went, and deletes it. In QEMU
(release build, 16 MB, on drives formatted by Genesis, 4 KiB clusters):

| Drive | Writing | Reading |
|---|---|---|
| USB stick, SuperSpeed (`-Usb`, plugged in through QEMU's monitor) | 134 MB/s | 883 MB/s |
| USB stick behind QEMU's full speed hub | 129 MB/s | 763 MB/s |
| NVMe (`-Nvme`) | 205 MB/s | 932 MB/s |
| SATA (the 128 MB test disk) | 62 MB/s | 284 MB/s |

Before USB drives and NVMe moved more than a page per command, and FAT
wrote its table once per cluster, those were 8, 9 and 2 MB/s writing and
42, 84 and 250 MB/s reading. QEMU doesn't hold a drive to its real speed,
so these show the overhead left, not what a real stick does: run
`diskbench` on the laptop for that.

## Checking PDFs

`cargo run -p genesis-pdf --release --example pdfcheck -- file.pdf <page> out.ppm [width]`
draws a page as the PDF app does and says how long it took; with
`--fonts` or `--xobjects` in place of the picture it lists the page's
fonts (and what draws each) or images. `.\pdf\tools\compare.ps1 file.pdf
<pages> <folder>` puts Genesis's pages beside Windows' own PDF engine's,
and `python pdf/tools/make_font_tests.py` writes Type 1 and CFF font test
files.

Drawing a page, in QEMU (release build, the PDF app's window at its
first size, timed in the app), before and after part 65 (glyphs drawn once per size and
quarter-pixel position, clips over the whole page skipped, a table-driven
inflate, images' repeated colours not worked out again, fonts kept from
page to page):

| Page | Before | After |
|---|---|---|
| A LaTeX paper (Type 1 fonts), pages 1 to 4 | 294, 373, 160, 202 ms | 77, 55, 63, 36 ms |
| A spec that clips to its page 91 times | 611 ms | 29 ms |
| Release notes with a CMYK picture | 708 ms | 127 ms |

## Test data and where it comes from

In the repository:

- `image/testdata`: pictures made by `image/testdata/make.py` and
  `make_webp.py`, checked against Pillow.
- `svg/testdata`: SVG files and Microsoft Edge's rendering of them.
- `tls/src/testdata/tls12.py`: values from OpenSSL.

Not in the repository:

- The Argon conformance suite's AV1 streams, used when present.
- Chromium's own MSE test files, fetched separately.
- Unicode's conformance test data, used when present.
- Intel's Wi-Fi firmware, used when it's in `firmware\iwlwifi`
  ([`firmware/README.md`](../firmware/README.md) says where to get it).
- `tests/test-account.txt`, the test disk's account, for tests that sign
  in (see [Headless runs](#headless-runs)).

[Video in Genesis](video.md) and [Video in web pages](media.md) say more
about the video and sound test data, and what each test checks.
