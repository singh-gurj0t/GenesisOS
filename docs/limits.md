# Known limits

Known limits to fix next, by area. The [roadmap](roadmap.md) has the bigger
picture.

- [Hardware](#hardware)
- [Networking and TLS](#networking-and-tls)
- [Browser](#browser)
- [Desktop and apps](#desktop-and-apps)
- [Kernel](#kernel)
- [Security](#security)

## Hardware

- **The touchpad driver has met one touchpad**, the Victus's ELAN pad,
  which works (pointing, tap to click, two-finger scrolling). QEMU has no
  I2C touchpad, so elsewhere only its hardware-free half is tested. It
  polls the pad every few milliseconds, as Genesis has no driver for the
  pad's interrupt pin (a GPIO), and it knows Intel's I2C controllers only.
  When the firmware leaves the I2C controller where it can't be reached
  (on the Victus, inside the graphics' memory), Genesis moves it to free
  address space and checks it answers there. `touchpad` shows what it did.
- **USB hubs are only tested in QEMU**, whose hub is a full speed one.
  High speed (USB 2) and SuperSpeed (USB 3) hubs follow the specification
  but haven't met real hardware yet.
- **USB drives take one command at a time**, each up to 120 KiB (as Linux
  asks of USB 2 drives) or 256 KiB at SuperSpeed, with the controller
  polled rather than interrupting, so nothing overlaps. In QEMU a stick
  reads at hundreds of MB/s and writes at over 100 MB/s; real sticks are
  slower, and untested at these sizes. Drives are spoken to the older way
  (bulk-only transport), not USB Attached SCSI. Drives with 4 KiB sectors,
  and USB card readers with several slots, aren't supported yet.
- **The battery and the firmware's keys are new**, and so far tried in
  QEMU (which has no battery: its tables load, and the power button
  works) and against the Victus's own tables on the build machine, not on
  the laptop itself. Genesis looks for the firmware's events every 50 ms
  rather than taking its interrupt, and its AML interpreter doesn't load
  further tables (`Load`) or wait on mutexes (nothing else runs AML).
- **Sleeping is new and untried on a real laptop**, and off unless
  Settings, Power turns it on for the lid. It's suspend-to-idle (the
  Victus has no S3): the screen's backlight goes off, Wi-Fi turns off and
  the processor idles, but with no graphics driver the display engine
  stays on, and the power button and the lid are looked at five times a
  second, so the platform may not reach its deepest state (S0ix):
  `battery` says how much of the sleep it did. USB, the disks and sound aren't put into low-power states, the
  touchpad isn't powered down (only not read), and there's no hibernation.
- **Intel's graphics sleep between jobs only if the firmware left them so**,
  or once `gpu sleep on` is typed, which hasn't been tried on a real chip and
  doesn't outlast a restart. Their speed stays what the firmware left.
- **The display's own power saving is what the firmware left**: its
  watermarks, which say how deep the memory may sleep while the screen is
  lit; whether the panel refreshes itself (PSR); and the display's sleep
  (DC5, DC6), which needs firmware of Intel's that Genesis doesn't load.
  `gpu` says how that stands and what Linux would set: [What the display
  allows](architecture.md#what-the-display-allows).
- **Saving power on battery is new and untried on the laptop**, and its
  savings are estimates until measured there (`power 60` measures).
  Wi-Fi dozes between beacons, NVMe drives enter their low-power states
  by themselves, the processor is biased towards saving power (its
  energy-performance bias, not Speed Shift), the second graphics chip can
  be turned off, and the battery saver (Settings, Power) dims the screen
  sooner, turns it off when idle, holds the processor below turbo and
  skips animations. PCI Express link power saving is left as the
  firmware set it (the Victus's FADT says the system mustn't change it).
- **Sound is output only**, with no microphone (laptops' microphones need
  Intel's DSP firmware) and no headphone-jack switching: speakers and
  headphones play together.
- **The disk drivers wait by polling.** It holds the disk's lock for the
  whole transfer instead of sleeping until the disk interrupts, and NVMe
  has one command in flight at a time (each up to 256 KiB).
- **Untested outside Genesis.** The FAT32 that Genesis writes hasn't been
  opened with another OS's tools yet.
- **The mouse must be captured in QEMU.** The PS/2 mouse reports movement,
  not position, so QEMU has to take over the host mouse. A USB tablet
  driver would let it move freely in and out of the window.

## Networking and TLS

- **Bluetooth is for keyboards and mice**, and hasn't met a real controller
  or device: it starts Intel's USB ones (TyP to Magnetor: the AX211's is a
  Solar) and has run against a simulated one. Not yet: headphones,
  touchpads' gestures and pens (one that also says it's a mouse is a
  mouse), volume and media keys, the lights on a keyboard (Caps Lock's),
  a device's battery level. Paired devices come back only once you've
  signed in (their keys are sealed with your password), so signing in needs
  the PC's own keyboard or a USB one; the same goes for waking a PC that
  sleeps, as Bluetooth is off meanwhile. Low Energy devices that only know the
  pairing from before Secure Connections are refused, and so are classic
  keyboards that want a PIN.
- **Networking is basic.** Intel e1000 cards, Realtek RTL8111/8168 ones
  (whose driver hasn't met a real chip yet: QEMU has no such card; `net`
  shows what it says), and phones' USB tethering (tested with QEMU's RNDIS
  device; not yet with a real phone).
- **Wi-Fi is new**: on the Victus's AX211 it scans, joins a WPA2-Personal
  network and carries traffic (tried there on 2 Dec, on 2.4 GHz). Routers
  that keep TKIP for group frames ("WPA/WPA2" mixed mode) should work but
  haven't been tried. With a router that does Wi-Fi 4 (HT) and WMM, Genesis
  joins as HT at 20 MHz on 2.4 GHz (two streams, up to 144 Mb/s),
  unpacking A-MSDUs. On 5 GHz it joins as HT at 40 MHz or as Wi-Fi 5 (VHT,
  MCS 0-9, two streams) at 80 MHz where the router and the country's rules
  allow, which hasn't been tried on a real router yet; not yet aggregation
  (A-MPDU block acks), 160 MHz, beamforming, Wi-Fi 6 rates or 6 GHz. A
  router that refuses a wider channel is joined at 20 MHz, one that refuses
  HT the older way (up to 54 Mb/s); a 5 GHz router that refuses us, or
  gives no address within 30 seconds, is left for the same network's 2.4
  GHz one. Genesis follows the rules the firmware gives for the country
  (first the world's, then the country it learns from what it hears): it
  probes only where they allow, listens elsewhere, and joins a radar (DFS)
  channel only to a router heard there, leaving at once when the router
  announces a channel switch. On battery, the card dozes between the
  router's beacons once nothing's been sent or received for 100 ms, as
  iwlwifi does by default (the router keeps what comes for it meanwhile,
  so the first packet after a pause can wait up to a beacon interval,
  about a tenth of a second); on the charger it stays awake. WPA3-only
  networks will need SAE.
- **TCP is a simple client**: what arrives after a lost packet is kept until
  the gap is filled, but what we send that's lost is resent from the first
  byte not acknowledged, its window stops at 64 KB (no window scaling or
  SACK), and the DHCP lease isn't renewed (QEMU's lasts a day).
- **TLS is the modern kind only**: 1.3, and 1.2 with ECDHE key exchange
  and AES-128-GCM or ChaCha20-Poly1305. Servers that only offer older
  ciphers (CBC, RC4, 3DES, the RSA or DHE key exchanges), only AES-256, or
  only TLS 1.1 and older are refused, and so are those that want a
  certificate from us in TLS 1.3. Certificates aren't checked for
  revocation, and the trusted roots are the 36 public ones the Windows PC
  Genesis was built on had (`tools/export-roots.ps1` exports them again; a
  site whose root isn't among them is refused, as is one that leaves out
  its intermediate certificate). Certificate dates are checked against the
  PC's clock, which Genesis reads as local time. The AES code uses table
  lookups, and the P-256 and P-384 arithmetic isn't constant-time, which can
  leak timing to other programs on the same machine; ChaCha20 and X25519
  are offered first for that reason.

## Browser

**Browser runs most pages, but not yet big sites' apps.**

- Pages' scripts run on Genesis's own bytecode engine, which has no JIT and
  still misses some of the language (it passes 91% of test262), so sites
  built as big JavaScript apps (most big ones) are slow or don't work yet.
  ES modules run (`<script type="module">`, `import`, `import()`: a React
  site built with Vite does), each file fetched as it's imported, so a
  site of many modules starts slowly; `crypto` has random values and
  UUIDs but no `crypto.subtle`, and observers (`MutationObserver`,
  `PerformanceObserver`) exist but never call back.
- Requests' bodies can only be text, and `FormData` is sent as a plain
  form (not multipart, so no file uploads). Downloads can be up to 4 GiB,
  as FAT's files can.
- Layout doesn't draw `rotate()`, box shadows, outlines or background
  images; gradients are drawn as a mix of their end colours, partial
  opacity blends only backgrounds and borders, transitions and animations
  jump to their end, grids have no named areas or template rows, and
  tables no `rowspan`.
- Text is set in Genesis's Noto fonts only: pages' own fonts (`@font-face`)
  aren't used, and scripts beyond Latin, Greek, Cyrillic, Devanagari,
  Gurmukhi and Arabic (Chinese, Japanese, Korean, emoji, Bengali, ...) show
  as boxes. Right-to-left text follows the Unicode Bidirectional Algorithm
  only roughly: a line's left-to-right words keep their order, but
  `<bdi>`, `unicode-bidi` and a `dir` inside a line aren't honoured. The
  window's title, what's typed in text boxes, buttons the page doesn't
  style and the reader view keep the desktop's bitmap text, Latin letters
  only.
- A site whose script hides its plain controls to build its own
  (Wikipedia's search box, say) loses them when that script needs more than
  Genesis has. `localStorage` lasts while the page is open, `alert` shows
  in the status bar, and `confirm` answers no.
- YouTube is read from its data instead, and its videos don't play there:
  pages' own `<video>`s play, but YouTube's own player (Alt+R loads its
  page as served) needs far more of the web than Browser has: scripts over
  1 MB, and more of the platform; see [Video in web
  pages](media.md#youtube).
- Media in pages: one element's sound at a time, no posters or captions,
  and `<video src>` downloads front to back (see [Video in web
  pages](media.md#phase-2-in-browser)).
- Pictures are PNG, JPEG, GIF (the first frame), WebP and SVG files; SVG
  written into the page itself (`<svg>` elements) isn't drawn.
- Forms' tick boxes and lists send what the page set, and can't be changed
  yet; boxes for a password show dots, but go over the connection like any
  other answer (fine over HTTPS). Sites that sign you in with JavaScript
  (most big ones) still can't, cookies or not.
- Which domains are public ones (like `.co.uk`) is guessed from their
  shape, as there's no list of them yet.
- Find only finds words on one line.

## Desktop and apps

- **Photos reads only EXIF's orientation**, to show a phone photo the
  right way up; the date, place and camera aren't shown yet.
- **Hindi and Punjabi go only into apps' text boxes.** The desktop's own
  drawing (window titles, the top bar, Files' names, the terminal, Start)
  still has Latin letters only, so a Hindi page's title shows as "?" there.
  InScript is the only layout (no phonetic typing, no AltGr characters
  such as ॐ yet), the choice isn't remembered after a restart, and the
  arrow keys step over a joined letter one character at a time.
- **Music plays MP3, FLAC, WAV and Ogg Opus.** AAC (`.m4a`), Ogg Vorbis
  and the lower-rate MP3s (MPEG-2 and 2.5: 24 kHz and under) aren't
  decoded yet; Music says so when asked to play one. A song
  is read whole into memory (so up to 64 MB), there's no shuffle, repeat
  or playlist, and album covers aren't shown.
- **The PDF viewer is a first version.** Type3 fonts aren't drawn from
  the file yet (their text shows in Noto, by its characters), and fonts a
  PDF names but doesn't embed (Times, say) show in Noto Sans. Encrypted
  PDFs open only when they need no password to read (Genesis can't ask for
  one yet). Tiling patterns, most shading kinds (only axial and radial),
  soft masks in graphics states, blend modes, JPEG 2000, JBIG2 and fax
  images (shown grey), and annotations and form fields aren't drawn. Text can't be selected or searched yet, and
  links and bookmarks don't work.
- **Drag and drop carries one thing at a time** (Files selects only one),
  and only files: not text between apps. Browser doesn't open dropped
  files yet; Notes, Code, Photos and Video do. A big copy happens while you
  wait, with no progress shown.
- **Zip archives only unpack**: Files can't make one yet, and encrypted
  archives, ones over 4 GB (ZIP64) and compression other than DEFLATE
  (bzip2, LZMA) aren't read.
- **Paint's window stays one size**, since its picture lives in the
  window's pixels. Resizing would need a canvas of its own.
- **An app can have at most 16 windows open at once.** A closed window's
  memory is freed straight away, so it can open new ones as it goes.
- **The terminal stays dark in light mode**, and Bounce keeps its own night
  sky.
- **Settings can't change the screen size.** The bootloader reads it from
  the boot drive, which Genesis keeps read-only; use `run.ps1 -Resolution`.
- **Notes is a first version.** Find ignores case for English letters
  only, and a very long note gets slow to edit, because it's laid out
  again after every change. (**Ctrl+F** finds, **Ctrl+H** replaces.)
- **Code is a first version.** It opens one file per window, doesn't wrap
  long lines, and has no completion, error checking or running of what
  you write. Find ignores case for English letters only and doesn't take
  patterns. Its font has Latin letters and common symbols: others (CJK,
  emoji) show as "?". Files up to 32 MB open.
- **Start shows as many programs as fit.** Past that it says how many more
  there are, and typing finds them; it will need to scroll.
- **Pipes are simple.** The commands in a pipe run one after another, not
  at once, so each one's output is held (up to 16 MiB) until the next
  starts. Only the filters (`grep`, `head`, `tail`, `sort`, `wc`) and
  programs read a pipe. Errors still show on the screen instead of going
  down the pipe, there's no `<` to read a file as input, and with no
  quoting, `|` and `>` always mean a pipe or a file.
- **Only one app at a time can wait for the keyboard.**
- **Keys held, with gaps.** A window that follows keys held
  (`track_keys`, as a game would) hears each key go down and come up,
  but not of keys already down when it came to the front. Genesis
  repeats a USB keyboard's key 30 times a second after half a second; a
  PS/2 keyboard (QEMU's, most laptops') repeats at whatever rate it was
  left at, while Wayland programs repeat at Genesis's.
- **Debug builds of apps are large (about 775 KiB)** because they carry debug
  info. Release builds are much smaller.

## Kernel

- **A sleeping core can be slow to wake.** When a thread becomes ready and
  the core that made it so is busy, that wakes a sleeping core at its next
  tick, up to 1 ms later. A sleep ends at a tick too, up to 1 ms late.
- **Some hardware is still looked at rather than heard**, which wakes the
  processor when nothing's happened: the Wi-Fi card until its interrupts
  have proved themselves (100 times a second while in a network, then 10
  when it's quiet; 1,000 while there's traffic either way), cable network
  cards with a cable in (as often), the touchpad (20 to 60 times), and the
  lid, power button and embedded controller (20 times). They could
  interrupt; Genesis takes the interrupts of USB controllers, the Wi-Fi
  card (on trial: see [Networking](networking.md#interrupts)), the
  keyboard and the mouse only. `wakeups` counts what wakes it.
- **The time needs a steady cycle counter.** It's counted by the
  processor's (its TSC) if that says it's invariant, as every processor
  since about 2008 does. On one that doesn't, or in a virtual machine that
  hides it (QEMU without `invtsc`), the first core's ticks are counted
  instead, and time is lost whenever it's too busy to take them. The wall
  clock is the PC's own, compared with it every 10 seconds: nothing sets
  it by a time server.
- **One lock for all scheduling.** That's fine for a handful of cores; many
  cores would want a run queue per core.
- **Files are read and written a piece at a time, but simply.** A file being
  written goes into new clusters that become its contents when it's closed;
  if the computer stops first, the file is as it was, but the clusters
  written are lost to every file until the disk is checked (on Windows), as
  Genesis has no disk check of its own. (What a program saved meanwhile
  with `fsync` stays.) A file open in a program can't be
  deleted, replaced or moved by another until it's closed, as on Windows
  (Linux programs, Wine's too, may, as on Linux). There's no cache of what
  was read, but for the Linux programs that are started, the files they map
  (below), and the first 64 bytes of up to 4,096 files a drive: reading a
  file twice reads the disk twice. Those first bytes and the folders kept
  (up to 4 MiB of them a drive) aren't given back when memory runs short.
  Adding to the end of
  an encrypted file writes it all again (a piece at a time), so no nonce is
  used twice; so does each `fsync` of one that was changed, however little.
  Files sealed whole by part 68 and before are still opened
  whole, up to 128 MiB.
- **Apps give back only their big blocks.** Blocks of 256 KiB and up go
  back to the computer when freed; small ones are kept for the app's next
  small blocks, so an app that once had many small ones keeps that memory
  until it ends.
- **The kernel heap gives back long free stretches only.** Every few
  seconds, free stretches of 256 KiB and up give their pages back; the
  heap's addresses stay its own, and memory broken up by small blocks
  stays as it is.

## Linux programs

- **Threads, with a few gaps.** Linux programs start threads (`clone`)
  and other programs, but only a program's first thread can run another
  program while others are running (`execve` from another says EAGAIN),
  a thread's name (`prctl`) isn't kept, and mutexes can't pass a
  waiting thread's priority on (priority-inheriting futexes say they're
  not supported). Up to 1024 threads run at once
  on Genesis, its own among them.
- **The network is IPv4, TCP and UDP.** IPv6 isn't there (programs fall
  back to IPv4), nor raw sockets (so a Linux program's `ping` doesn't
  work; Genesis's own `ping` does), or Linux's own (netlink: `ip` and
  `ifconfig` don't work). A port opened in the firewall for a server stays
  open until Genesis restarts.
- **Sockets between programs, with two gaps.** Linux programs talk
  through sockets named by files or abstract names (AF_UNIX) and pass
  open files over them, but a message can't carry who sent it
  (SCM_CREDENTIALS; SO_PEERCRED says who's at the other end), and a
  socket sent over itself (or over one it holds) is let go of only when
  Genesis restarts: Linux finds and frees those.
- **Linux programs' windows, with gaps.** A Wayland program's window is
  on the desktop: the user can resize and close it, type in it, use the
  mouse there, and copy and paste text with Genesis's clipboard; but
  the keymap is the US one, without the keypad's keys but Enter and *
  (typing in Hindi or Punjabi doesn't reach it), the clipboard holds
  text only (no pictures, no files), and nothing is dragged between
  windows. A program can maximize its window but not make it fill the
  whole screen (fullscreen). Its menus (popups) open, but within its
  window: one that doesn't fit there is flipped or slid inside it (or
  cut shorter), never drawn past the window's edge. The window itself
  is drawn without transparency (its own alpha is ignored; its
  subsurfaces' counts), and there's no scaling of the screen (HiDPI);
  a buffer shown bigger or smaller (a viewport) takes the nearest pixel,
  not a smooth blend. Programs made only for X11 don't run
  (there's no Xwayland). GTK 4 and Qt programs draw with OpenGL, which
  now works, drawn by the processor (below), but none has been tried;
  GTK 3 ones work (`galculator`). Holes can't
  be punched in shared memory (`fallocate`), which `foot` notes and does
  without.
- **Windows programs, with gaps.** Wine runs Windows programs, 64-bit
  and 32-bit ones (`cmd`, Notepad, 7-Zip and the rest: see
  [Using Genesis](using-genesis.md)), but:
  - a Wine folder made before 32-bit programs ran has an empty
    `C:\windows\syswow64` (making its 32-bit half failed then), and
    updating it doesn't fill it, as Wine takes 32-bit programs that
    aren't there from its own copies only while it makes a folder:
    `WINEBOOTSTRAPMODE=1 wine wineboot -u` does (five minutes in QEMU);
  - 16-bit ones (Windows 3.1's, DOS's) haven't been tried, and would
    need segments of their own in a table Genesis doesn't make
    (`modify_ldt`); and 32-bit Linux programs don't run (`int 0x80`
    answers only the two calls Wine's 32-bit side makes);
  - making a new Wine folder takes minutes, not seconds (five in QEMU),
    and every Windows program takes seconds to start; a program's first
    window can fail when the computer is busy, as Wine gives its desktop
    process ten seconds to start (run it again);
  - the pointer shows no resize arrows over their windows' edges
    (Genesis draws its own pointer, not the program's);
  - PuTTY sends what's typed as UTF-16 (each letter, then a zero byte),
    for a reason not found yet (Notepad++ gets the same keys right);
  - 3D is drawn by the processor (below): OpenGL and Direct3D 9 work
    (tried with small test programs, 64-bit ones), Direct3D 10 and 11 go
    the same way (wined3d) but weren't tried, and there's no Vulkan (so no
    Direct3D 12 and no DXVK);
  - Wine's Gecko (its HTML engine) hasn't been tried;
  - programs for .NET Framework run with Wine Mono installed, in the
    terminal and with Windows Forms. 64-bit ones and those made for any
    processor have been tried, not ones made only for 32-bit (for those, a
    Mono installed before 32-bit programs ran has to be installed again:
    two helpers of its installer are 32-bit). Only programs written to test
    this have been tried, not WPF or a real application;
  - programs for the newer .NET (5 and later) run if they bring their
    own runtime, but one whose threads calculate without a pause can
    stop for good when it collects garbage, using the processor all the
    while: .NET stops a busy thread with a "special user APC", which
    Wine 11.21 takes but doesn't interrupt the thread for. That's Wine's
    own (its server's code says so, and a small program shows it; it
    hasn't been compared with Wine on Linux), not something Genesis can
    put right, and .NET has no setting to do without;
  - with `WINEDLLOVERRIDES="mscoree,mshtml="`, which keeps Wine from
    offering Mono, no .NET program runs, the newer kind neither: use
    `"mshtml="`;
  - Wine's debugger can't attach to a program (there's no `ptrace`), so
    a crash gives no list of calls;
  - Wine says RpcSs, Windows' COM service, didn't start, so programs
    that use COM between processes may fail; and its list of network
    adapters is empty (there's no netlink), so programs that look for one
    find none.
- **The GPU shows the desktop only when asked** (`gpu screen on`), which
  hasn't been tried on a real chip. While it does, the chip sleeps only
  after `gpu sleep on`, its speed stays what the firmware left, only the
  laptop's own panel (pipe A) is shown, and a second screen the firmware
  mirrored it to keeps the picture it had. It only copies finished frames:
  the drawing is still the processor's. After sleep it stays off till
  asked for again.
- **3D is drawn by the processor.** OpenGL (Linux and Windows programs)
  and Direct3D 9 (Windows programs) work through Mesa's llvmpipe, which
  does the GPU's work on the processor's cores. That's enough for small
  3D: in QEMU a spinning cube draws hundreds of times a second, and a
  grid of 400 of them 68 to 177 times a second (see
  [Graphics](architecture.md#3d-drawn-by-the-processor)). Modern games
  need the GPU, which Genesis doesn't draw 3D with yet; none was tried.
  (There's a [render node](architecture.md#the-render-node-devdrirenderd128)
  for Mesa's Intel driver, off unless asked for, but behind it is a
  simulated chip that draws nothing. Behind it, too: each batch is run
  before its call returns; buffers a program asks to have write-combined
  are write-back; there are no fence files (syncobjs are there), no
  buffers in a program's own memory (userptr), and no video engines.)
  There's no Vulkan (Alpine's `mesa-vulkan-swrast` and `vulkan-loader`
  aren't installed: a download). Frames that wait for the screen (swap
  interval 1, which Wine's OpenGL uses unless a program asks otherwise)
  come at the desktop's pace, which in QEMU follows the guest's slow
  clock (13 to 122 a second in two runs).
- **Chrome for Windows: its window works, but it isn't for use.** Tried with
  Google's Chrome for Testing 159 (64-bit, no installer) under Wine, in
  QEMU with 4 processors and 2 GB, drawing without a GPU:
  - `chrome.exe --version` ends well after about 8 seconds;
  - all in one process (`--single-process`), it fetches a page from a
    server, runs its script and prints what came of it (`--dump-dom`) in 77
    seconds, makes a right picture of it (`--screenshot`) in 97, and opens
    its window on Genesis's desktop, with the page in it, in about a
    minute. Typing, clicking, scrolling, going to an address (https too),
    dragging the window and closing it work, slowly: a quick drag is over
    before Chrome asks for its window to be moved. That's some 90 threads
    and 860 to 900 MB for Chrome's main process, beside Wine's own 18
    processes (514 MB);
  - as it's meant to run, in several processes, it doesn't get to a page,
    with 3 GB either: the memory is gone before the page is fetched.
    `chrome.dll` is 303 MB, and its parts don't start at whole pages in the
    file, so Wine can't map them, which would share them between the
    processes: it reads them all into each. Chrome is then ended, or waits
    for good for the process it lost. It hasn't been tried with more, nor
    since equal pages are kept once, which is meant for just this;
  - always with `--no-sandbox`: Chrome's sandbox, which keeps a page that
    breaks into Chrome from the rest of the computer, hasn't been tried
    under Wine here. Without it, and all the more in one process (which
    Chrome's makers keep for testing), **don't open pages you don't trust,
    or sign in to anything**;
  - always with `--disable-features=EagerlyResolveCoreDllsImports`: Chrome
    159 wants every function it may use from Windows's libraries at its
    start, and Wine 11.21 lacks one (`GetPointerDevice`), on Linux too;
  - its icon for Windows's notification area comes up in a little window
    of Wine's over the tabs, and takes the keyboard: click in Chrome's
    window first. Sound, video and downloads haven't been tried in it.
- **Microsoft Office and Photoshop: not tried.** They're paid programs, to
  be tried only with a copy and a licence of your own. What they need beyond
  what Chrome does, from their makers' requirements and what they're made
  of (none of it tested here):
  - Office: an installer that is partly 32-bit and a service of its own
    that fetches and updates it (Click-to-Run); your sign-in, and parts of
    Outlook and others, in a window that is Edge's engine (WebView2:
    Chromium again, so what stops Chrome stops those); programs talking to
    each other through COM (RpcSs, above); and Direct3D for its drawing,
    or drawing without a GPU, which is slower;
  - Photoshop (28): Adobe's own app to install it and sign in (WebView2
    too, and services that run all the time); a GPU with Direct3D 12
    (feature level 12_0) and 1.5 GB of its own, and Linux programs have no
    GPU here; a processor with AVX2 (the laptop's has it, QEMU's plain one
    hasn't); 8 GB of memory at least; and big files changed in place (its
    scratch files, documents over 128 MiB), which Genesis holds whole in
    memory and refuses over 128 MiB, and FAT32 can't hold over 4 GiB.
- **Linux programs' sound plays, and that's all.** They play through
  ALSA's devices (alsa-lib, and through it `aplay`, `speaker-test`,
  Wine), but can't record (there's no capture stream: microphones wait
  for Genesis's own), pause a stream (PAUSE says it isn't there, so
  programs stop and start again), or change the volume through ALSA's
  mixer (there are no controls: the volume is Genesis's, in Settings).
  A stream's buffer is at least twice what Genesis's mixer writes ahead
  of the card and 20 ms more (about 120 ms on the laptop, more in QEMU),
  so sound starts that much later than a program asking for less would
  like; REWIND takes back only what the mixer hasn't mixed yet. alsa-lib
  has no settings for Genesis's card (`/usr/share/alsa/cards`), so
  `default` is the card through `plug`, and `dmix` isn't used (or
  needed: Genesis mixes).
- **No sandboxes for Linux programs.** Genesis has no namespaces, no
  seccomp filters and no capabilities, so a sandbox (`bwrap`) can't be
  made: asked for one, Genesis says so, as a Linux built without them
  does. GTK's image loaders (glycin) then decode pictures in a program of
  their own, unsandboxed (they print a warning that says so).
- **Pseudo-terminals, mostly.** Terminal apps (`foot`) run shells on
  them, with Linux's line editing and Ctrl+C; but `/proc/self/fd` isn't
  there, so `ttyname` and `tty` can't say which terminal is theirs, and
  Ctrl+Z stops nothing (no process can be stopped yet).
- **No hard links.** FAT has none, so `link` says EPERM (fontconfig's
  cache isn't written, and fonts are looked at afresh each time).
- **Signals, mostly as Linux's.** A program's handler for a signal runs as
  its system call returns, or at once if it's busy. A program can't be
  stopped and carried on later (Ctrl+Z, `kill -STOP`): those signals do
  nothing,
  so a shell's `fg` and `bg` have nothing to move. A signal sent to a program
  as a whole goes to whichever of its threads notices first, where Linux
  prefers the first thread: with a handler that doesn't ask for calls to
  be restarted (SA_RESTART), another thread's wait may be cut short.
- **One terminal, which knows what terminals have long known**: moving
  the cursor, clearing, colours (the 16, the 256 and any), scrolling part
  of the screen, a second screen for full-screen programs. Not the mouse,
  pasting, or characters two columns wide; Page Up and Page Down scroll
  Genesis's terminal rather than reaching the program.
- **What's done to files is heard of** (inotify), whoever did it, but not
  what another computer does on a drive they share, and what's done to a
  file through shared memory only once it's saved. fanotify and `dnotify`
  aren't there.
- **Processor time is shared between a program and the kernel by the
  timer's interrupts**, 1,000 a second, as on Linux: how much of a short
  program's was which is a guess, its sum isn't. `getrusage` tells no more
  than the times (memory, page faults and switches are 0), and a load
  average isn't kept (`/proc/loadavg` says 0).
- **Files are Genesis's.** A file opened for reading and writing at once (or
  to write into as it is) is read whole when it's opened, so at most 128
  MiB, and written back when the last that writes to it closes it, if
  it was changed: a power cut before then loses the changes since it was
  last saved (`fsync`, `fdatasync`, `msync`, `sync`). Of a file that's not
  encrypted, and 256 KiB or more, only the 4 KiB pieces that changed are
  written, if they're no more than 4 MiB and a quarter of it; they're noted
  in a hidden file first (`.genesis-changes`), so the file is never left with some of them. (But
  if the power goes just then, another system that reads the drive before
  Genesis has started from it again may find such a file.) Each time, the
  file's chain of clusters is followed again from its start, so a small
  change costs more the bigger the file is (5 ms at 256 KiB, 9 ms at 32 MiB,
  in QEMU). A file written
  under O_SYNC is saved at every write. Linux programs that have one
  file open share it, as on Linux: each reads what the others write at once.
  To do that, a file one program writes as it goes is held whole in memory
  once another opens it, so it can't be opened by another when it's over 128
  MiB by then. Genesis's own apps can read such a file too, but not write to
  it; the terminal's own commands and Files can copy it, as it was last
  saved, and nothing else until every program has closed it (and let go of
  its memory, if it's mapped shared). While they copy a folder, Linux
  programs can save what's in it, but not rename or delete it (EBUSY).
  `stat` by a file's name gives the size it was last saved with. A file's
  number (`st_ino`) is made of its path, so it changes when the file's
  renamed, unless a program has it open. A rename to another drive fails
  (EXDEV), as on Linux: `mv` copies the file then. Locks
  (`flock`, `fcntl`'s) are real between Linux programs, but one waiting for
  itself isn't told so (EDEADLK): it waits. FAT has no owners or
  permissions: every file is the user's, and `chmod` changes nothing.
  Symbolic links are kept as small marked files (Linux programs follow them;
  to Genesis's own apps they're files), and hard links (`ln` without `-s`)
  fail. A file deleted while it's open, or replaced, is kept under a hidden
  name (`.genesis-replaced-N`) until it's closed; if the computer stops
  first, it stays there. A folder can be renamed while Linux programs have
  files in it open, but not while something in it is being copied, or
  written by one of Genesis's own programs (EBUSY), and Files and the
  terminal's own commands refuse as long as anything in it is open; a
  program whose current folder is in it keeps the old name; and a folder
  can't be renamed onto another, even an empty one. If the power
  goes in the middle of a rename, a file may be left with both names: delete
  neither before one's been copied (FAT has no journal to finish the job
  by). Extended attributes (programs' own, `user.`) are kept in a hidden
  file beside theirs, `.genesis-attributes.NAME`, which another system sees
  as a file: moving `NAME` there leaves it behind. A name over about 235
  bytes has no room for one, so it can't be given attributes. Times are the
  PC's clock, taken as UTC.
- **Files mapped into memory share their pages, but simply.** A file a
  Linux program maps is read a page at a time as it's touched, and kept
  once for every program (the page cache), but:
  - A file written through a descriptor shows its new contents in the
    mappings that read it (mapped private, or shared but only to read)
    once they're on the drive, when the last program writing it closes it:
    until then descriptors show the new contents and those mappings the
    old, where on Linux both show the new at once.
  - A file mapped private while someone writes to it is copied then (its
    contents aren't on the drive yet). One open to write, mapped shared,
    is memory that every program mapping it gets, one with the file for
    whoever opens it, and saved when the last who may write to it closes
    it, or lets go of the memory: a power cut before then loses what was
    written since the last `msync`. (That saves all of the file, not only
    the part it's asked to, and MS_ASYNC does nothing, as on Linux.) A program that mapped it only
    to read before sees those changes once they're saved. When such a
    file's cut shorter, programs that had used the part cut off still have
    it as it was, though the file grows again (on Linux it's gone, and
    touching it ends them: SIGBUS).
  - A file open to change is its editor's, whole (so the 128 MiB limit
    above stays): the cache only has what's on the drive.
  - A mapped file made shorter: pages past its new end that a program
    has keep what they had (Linux would end it with SIGBUS on touching
    one); ones it hadn't touched fault.
  - A mapped file is in use, as an open one is: a Linux program's
    `unlink` takes its name away and keeps it under a hidden name until
    the last mapping goes, and `rename` moves it, the cache with it; but
    Genesis's own apps can't delete, move or rename it meanwhile.
  - A page first touched while its file is being saved waits until that's
    done, and the program's other threads wait with it if they change its
    memory or touch a new page too.
  - A running program's file written into (not replaced, as installers
    do) changes under it: Linux refuses that (ETXTBSY).
  - The cache gives pages back only when memory runs short, in no
    particular order (not the least used first).
- **There's no swap.** When memory runs out, the Linux program that has the
  most is ended, unsaved work and all, as on Linux without swap. Which one
  can't be chosen (no `oom_score_adj`), and one program can't have more
  than three quarters of the memory.
- **Equal pages are kept once, whoever's they are.** Linux programs' pages
  with the same contents become one (see [Linux
  programs](architecture.md#linux-programs)), and writing to such a page
  takes a little longer, so a program could find out by timing it that
  some other has a page it guessed. All Linux programs are the same user's
  here, and may read each other's memory anyway. Linux merges only what a
  program offers; Genesis can't be told to leave a program's alone.
- **Memory taken away during a call, mostly as Linux.** If a thread
  unmaps (or protects) memory another thread's system call is using, the
  call fails with EFAULT, as on Linux, but: a write to a file, a socket
  or a terminal copies its bytes in before it waits, so it writes them
  all; a read from a socket or a terminal loses what it read; and a copy
  already under way can still read memory made `PROT_NONE`. See [An app's
  memory in a system call](architecture.md#an-apps-memory-in-a-system-call).
- **Only some of /proc**: a folder for each process (`stat`, `status`,
  `cmdline`, `comm`, `exe`), `self`, `stat`, `mounts`, `meminfo`,
  `uptime`, `version`, `loadavg` and `cpuinfo`: enough for `ps`, `top`,
  `df`, `free` and `uptime`. Of /sys, only which processors there are
  (`devices/system/cpu/online`), as Wine and glibc count them.

## Security

- **One account, and encryption hides contents, not names.** With
  **Encrypt my files** on, someone with the drive can't read your files,
  but can see their names, folders and sizes. It's off until you turn it on.
- **Security is reviewed, not proven.** Every place outside data comes in
  (network packets, websites' TLS, drives and USB devices, programs'
  system calls) has been reviewed and hardened, but some gaps are known:
  a program can still use up the kernel's memory (there are no per-program
  limits yet), SMAP isn't used, a TLS connection the network cuts off
  with a plain TCP close is taken as finished, and certificates with name
  constraints are refused rather than checked.
