# Genesis OS

An operating system written from scratch in Rust, with no Linux or Windows
underneath. We wrote all of it ourselves:

- the bootloader
- the kernel
- the drivers
- the scheduler
- the desktop
- the library apps are built on

"Genesis" is a codename. To rename the OS, change `OS_NAME` in
`kernel/src/main.rs`.

![The Genesis desktop, "Glass": glass capsules either side of the Dynamic Island, frosted title bars, and the shelf with the Genesis mark in its middle](docs/desktop.png)

## Why we can win

- **Memory-safe from the first line.** Microsoft reports that about 70% of its
  security bugs are memory-safety errors, which Rust rules out. Windows can't
  get this without rewriting decades of C and C++. We start with it.
- **No legacy.** No 1990s compatibility layers, registry or driver models to
  carry around. We design the system for today's hardware and users.

## Run it

You need Rust (`winget install Rustlang.Rustup`) and QEMU
(`winget install SoftwareFreedomConservancy.QEMU`).

```powershell
.\run.ps1              # build, then boot full screen, shaped and sized like your display
.\run.ps1 -Windowed    # same, in a window
.\run.ps1 -Resolution 1280x800   # another screen size (the closest mode of that shape)
.\run.ps1 -Release     # an optimized build
.\run.ps1 -Headless    # boot without a window; prints the serial log, saves a screenshot
.\run.ps1 -Headless -Type help,"run hello"   # same, typing these commands into the OS first
.\run.ps1 -FreshDisk   # start over with a blank data disk
.\run.ps1 -Software    # emulate the processor in software (slow) instead of using the real one
```

Genesis takes your display's real resolution (before Windows display
scaling, up to 2560x1600), so it has your display's shape and fills it
full screen without black bars. The bootloader picks the screen mode
closest in shape and size; the size it asks for is kept in
`genesis\display.txt` on the boot drive. QEMU's SDL window scales the
picture to fit on the graphics card, and Windows display scaling is kept
out of the way (a compatibility setting applies to that QEMU only).
**Ctrl+Alt+F** switches between full screen and a window. (QEMU's other
window, GTK, scales in software on every refresh of the screen, which on a
fast display starves the virtual PC: Genesis then takes most of a minute
to start.)

QEMU is the program that pretends to be a whole PC (processor, memory,
disks, graphics card) so Genesis can run inside Windows; the TianoCore logo
at startup is that pretend PC's firmware (its "BIOS"), which then starts
our bootloader. When Windows' hypervisor is available (the Windows
Hypervisor Platform feature), `run.ps1` has QEMU run Genesis on the real
processor, many times faster than emulating one; otherwise QEMU falls back
to emulating it. Genesis's clock ticks 1000 times a second and the desktop
redraws up to about 200 times a second while something moves, enough for a
144 Hz display. (Emulated, the virtual PC's clock can fall behind, so
animations look slow there; on a real PC they take a quarter of a second.)

The pretend PC has a sound card (Intel HD Audio), which plays through
Windows, and a network card (Intel e1000) behind QEMU's built-in router,
which shares your PC's internet connection.

If PowerShell says running scripts is disabled, run
`powershell -ExecutionPolicy Bypass -File .\run.ps1` instead (that allows
this one script, this once).

### Starting

While Genesis starts, the screen is black and the Genesis mark rises: a
thin line of light, a white disc coming up over it, then its dim
reflection below. Then come its name and a thin bar that fills as each part
of the system comes up, with what came up last written small beneath it.
The rise is six pictures cut from a storyboard ChatGPT drew
(`docs/concepts/boot-storyboard.png`; `tools/boot-frames.py` cuts and lines
them up), each fading smoothly into the next. The full boot log is in
the terminal once the desktop is up (and in the hardware report). If
Genesis crashes while starting, the end of the log and the error take over
the screen instead.

![Starting: the Genesis mark risen, its name and the bar](docs/boot.png)

### Signing in

The first time Genesis starts, it asks for your name and a password (the
password is optional), and makes your account. From then on it starts at
the **lock screen**: the time over the blurred wallpaper, your initial and
your name, and the password field. **Windows key + L** locks it again
whenever you step away. While it's locked, nothing else is drawn and no
typing reaches anything else, including anything typed while Genesis was
still starting.

Pressing Enter checks the password on a thread of its own, while three
dots in the button show it's working, and the lock screen then fades away
into the desktop (locking fades the other way). The check is slow on
purpose, to make guessing slow; on processors with SHA instructions (most
since 2019, the Victus's included) it takes a tenth of a second or less.

The password is never stored: only a check value made from a salted
PBKDF2-SHA256 hash of it (600,000 rounds), in `/data/genesis/account.txt`. **Settings → Account**
changes your name or password (leave the new password empty to sign in
without one). Without a data disk there's nowhere to keep an account, so
there's no lock screen either.

![The lock screen](docs/lock-screen.png)

### The desktop

Genesis then shows a desktop with a terminal and Task Manager. Its
look is called **Glass**, and it's Genesis's own: quiet frosted panels
that show the wallpaper blurred behind them (without pushing its colours
up), soft deep shadows, neutral greys (or near-whites in light mode), and
one flat accent colour, blue by default, for what has your attention. No
glows and no gradients. Everything that grows out of the Dynamic Island is
black, like the island. The wallpaper, **Dunes**, is sculpted sand at
twilight (at dawn in light mode), and the app icons are painted tiles:
pictures in `assets\` (see [assets/README.md](assets/README.md)), which
Genesis replaces with its own drawings if they're missing. Everything that
moves does it on springs, the way things move on a phone: windows grow in
and shrink away, slide when they snap, and fly into the shelf when
minimized.
Switching between dark and light is instant and fades smoothly: the other
look's wallpaper and glass are drawn ahead of time, on another core. The
Genesis mark is a disc cut by a horizon: something rising.

- **The mouse.** Click inside QEMU and it takes over your mouse; press
  **Ctrl+Alt+G** to get it back.
- **Along the top** there's no bar: two capsules of frosted glass float
  either side of the Dynamic Island, with the wallpaper between them. The
  left one has the Genesis mark (which opens the launcher) and the name of
  the app in front (click it for its window's menu: minimize, maximize,
  snap, close); the right one has the battery on a laptop (how full,
  green with a bolt while charging, red when nearly empty; click it for
  the time left), the network, the volume and the date.
- **Control Center** (click the network or volume icon, or press
  **Win+A**): four tiles: the network (on PCs with an AX211, Wi-Fi: it
  turns Wi-Fi on and opens the **Wi-Fi panel**, and says when the cable's
  what's in use; on others, the cable), dark mode, Focus (Do Not Disturb:
  news waits in the notification center instead of the island) and the
  firewall,
  sliders for the screen's brightness (on laptops with Intel graphics) and
  the volume, and Settings and Lock.
- **The Wi-Fi panel** (Control Center's Wi-Fi tile): a switch, the network
  Wi-Fi is in, and the networks around (strongest first, each with its
  signal and a lock if it has a password), and Scan. Click one and it opens
  in place: what it is, the password (8 to 63 characters, shown as dots and
  wiped from memory once used) and Connect; the network Wi-Fi is in opens
  to Disconnect. Joining says how it went in the island. Networks joined
  are remembered (**Saved**): their passwords go in Genesis's keychain,
  sealed with a key made from your password, and after a scan Wi-Fi joins
  the strongest one it knows by itself. At sign-in it turns itself on to
  do that, unless you last turned it off. A saved network opens to
  Connect (no password) and **Forget**.
- **The notification center** (click the date, or press **Win+N**): this
  month's calendar, and everything the island has told you, with the time.
- **Search** (**Ctrl+Space** or **Win+S**): a box in the middle of the
  screen that finds apps, settings and the files on your data drive as you
  type; the arrow keys choose and **Enter** opens. Type a sum (`12*7+3`,
  `2^10`, `(4+5)/3`) and its answer comes first; **Enter** copies it.
- **Screenshots**: **Print Screen** saves the whole screen, **Alt+Print
  Screen** the window in front, as a PNG in `/data/Pictures` (named for
  when it was taken); the island says when it's saved.
- **A laptop's keys and battery.** The volume keys (and mute) and the
  brightness keys work wherever you are, even locked, and the island shows
  the level. The battery shows along the top, and the island warns at 20%,
  10% and 5%. The power button opens the launcher with **Shut down** ready
  to confirm; press it again to shut down. Locked, or at the sign-in
  screen, it shuts down at once, unless a program's window is open (it may
  hold unsaved work): then it does nothing. The battery, the charger, the
  brightness keys and the power button come through the firmware's ACPI
  tables, which Genesis runs with an AML interpreter of its own; `battery`
  in the terminal shows what it found and did.
- **Task View** (**Genesis key+Tab**, or right-click the mark on the shelf):
  every window glides into a grid over the blurred wallpaper. Click one to
  bring it forward, or press **Esc** to put everything back.
- **Desktop icons** down the right edge: the drives, and whatever is in a
  `Desktop` folder on your data drive. Double-click to open.
- **Right-click** almost anything: the desktop (a new folder, Terminal,
  the wallpaper, hiding the icons), an app on the shelf (its windows, a new
  window, minimize, close), the mark on the shelf (Task View, Files,
  Terminal, Settings), a window's title bar (minimize, maximize, snap,
  close) or a desktop icon.
- **The Dynamic Island** is the black pill at the top in the middle,
  showing the time. It grows smoothly into whatever it has to say:
  - point at it (or click it) for a glance at the time, the date, the
    network, the volume and the open apps. Drag the volume slider (or
    click along it) to set the volume, and click the speaker to mute; the
    mouse wheel over the island or the speaker at the top right turns it
    up and down too;
  - while an app opens, it says so, with a spinner until the window
    appears; it also says when the network connects or its cable comes
    out, when a drive is plugged in or taken out, and when the volume
    changes;
  - and it grows into the launcher (below).
- **The shelf** floats along the bottom: a capsule of glass with the
  Genesis mark raised in its middle. Apps that are resting sit to the left
  of the mark, and the ones running to its right: open an app and its icon
  slides across; close it and it slides back. A short bar under a running
  app shows it's open, a longer one in the accent colour marks the app in
  front. Icons swell smoothly as the pointer passes over them, and pointing
  at one shows its name. Click an
  app to start it (its icon hops), to bring its window forward, to
  minimize it if it's in front, or to bring it back.
- **The launcher.** Click the mark on the shelf or at the top left, or
  press the **Genesis key** (the Windows key), and the island grows down
  into the launcher, black like it, with the time still at the top: a
  search box, the apps, and every other program. Click an app, or just
  start typing: it shows what matches, **Enter** opens the chosen one (the
  arrow keys choose), and **Esc** shrinks it back into the island.
- **Restart and Shut down** are the round buttons at the bottom right of
  the launcher. Click one twice (the first click asks to be sure). Every window is
  asked to close first, so an app with unsaved work, such as Notes, can ask
  whether to save it. Meanwhile the island says how many apps it's waiting
  for, with **Cancel** and **Shut down now**. The disks are flushed before
  the power goes. The terminal's `shutdown` and `reboot` work too.
- **Windows.**
  - The window in front has a title bar of frosted glass over the
    wallpaper and a deeper shadow; the others sit back, their title bars
    flat.
  - Drag a window by its title bar, or resize it by its bottom-right
    corner (the pointer changes there).
  - **Snapping.** Drag a window against the left or right edge of the
    screen to fill that half, into a corner for a quarter, or against the
    top to maximize it; a tinted pane shows where it will go. **Snap
    layouts:** rest the pointer on a window's maximize button and pick a half,
    a quarter, a third or the whole screen. Drag it away again and it gets its old
    size back. **Windows key + Left/Right** does the same from the
    keyboard, **Windows key + Up** maximizes, and **Windows key + Down**
    restores (or minimizes).
  - A window's buttons are in a small capsule at the right of its title
    bar, drawn as thin lines: minimize (a dash), maximize (a square; two
    when it fills the screen, to put it back) and close (a cross, which
    turns red under the pointer). The title and the app's icon are at the
    left. Double-clicking a title bar maximizes or restores the window. **Alt+F4** closes the
    window in front.
  - If an app stops responding, click its close button again after a few
    seconds and Genesis ends it.
- **Task Manager** shows what Genesis is doing, like Windows' Task
  Manager, with a glass sidebar of pages:
  - **Processes**: each app and each part of Genesis, its state, its share
    of the processor and its memory, shaded more strongly the more it uses.
    Click a column to sort by it. Choose an app and press **End task** (or
    Delete) to stop it; `kill <number>` in the terminal does too.
  - **Performance**: tiles for the processor, memory, disks and network,
    each with its last minute in small; the one you pick gets a big graph
    and its figures (speed, up time, threads, memory in use and free, disk
    and network speeds, the address and router), and the processor a bar
    for each core.
  - **Details**: each app (with how many threads it has) and each of
    Genesis's threads, with its number, state, core, share of the
    processor and processor time.
  - **System**: the processor and its speed, memory, display, graphics,
    sound, network card, USB and drives, and Genesis's version, up time
    and protections.
- **Settings** (in the dock) changes how Genesis looks and behaves, at
  once and everywhere, apps included:
  - Appearance: **Dark** or **Light**; the accent colour (**Orange**,
    **Blue**, **Green**, or **Graphite** for none at all); and the
    wallpaper (**Aurora**; **Dunes**, sculpted sand dunes at twilight, or
    at dawn in light mode; **Lagoon**, clear shallow water over rippled
    sand, by moonlight or in midday sun; a topographic map of
    **Contours**; a fine grid of **Dots**; or **Plain**). The picture
    wallpapers show on their tiles as themselves.
  - Account: your name and password, and **Encrypt my files** (below).
  - Sound: the volume and the startup chime.
  - Pointer and clock: how fast the pointer moves, and 24- or 12-hour time.
  - About this PC: the processor, memory, screen, network and sound card.

  Settings are saved in `/data/genesis/settings.txt` and come back at the
  next start.
- **Apps in windows.** Browser, Notes, Photos, Calculator, Paint and
  Bounce are ordinary apps from the boot drive that open windows of their
  own. You can also start them from the terminal: `browser &`, `notes &`
  and so on (without `&`, the terminal waits until the app ends). Browser,
  Notes, Photos, Bounce and Settings can be resized, snapped and maximized,
  and lay themselves out again to fit.
  - **Browser:** reads web pages, over HTTPS (Genesis's own TLS) or
    HTTP, the way a reader view shows them: their text, headings, lists,
    links and code, in the desktop's fonts and colours. It has **tabs**:
    **+** or Ctrl+T opens one, **×** or Ctrl+W closes it, and Ctrl+Tab
    goes to the next. A new tab shows search boxes for the web, Wikipedia
    and YouTube, with the first ready to type in. **Forms work**: type in a
    page's boxes and press Enter or its button (search boxes, mostly;
    both kinds, GET and POST, are sent). Pages the server sends compressed
    (gzip) are unpacked. Type an address in the bar at the top, or some
    words to search for them (with DuckDuckGo Lite). Click a link to follow it; **←** and **→** (or Alt+Left and
    Alt+Right) go back and forward, and Ctrl+L goes to the address bar.
    **Ctrl+click** a link to open it in a new tab behind this one.
    **Ctrl+F** finds words on the page: every match is highlighted, and
    Enter (or the arrows) goes from one to the next. The **star** beside
    the address (or Ctrl+D) **bookmarks** the page; the new tab page lists
    the bookmarks and the pages visited lately, and **Ctrl+H** shows the
    whole **history**, with a link to clear it. As you type in the address
    bar, it **suggests** bookmarks and pages you've visited (pick one with
    the arrow keys or the mouse). Bookmarks and history are kept in
    `/data/Browser` on the GENESIS drive (encrypted with your other files,
    if that's on). Files that aren't pages (a PDF, say) are **downloaded**
    to `/data/Downloads` as they arrive, while you go on browsing; the
    **downloads list** (Ctrl+Shift+Y, or `genesis://downloads`; Ctrl+J is
    the script console) shows each one's progress, speed and time left,
    with a link to stop it. A link to a picture shows the picture.
    **Loading never makes you wait**: pages, style sheets, scripts and
    pictures come over threads of their own, up to six connections at a
    time to each site (as in Chrome), kept open and used again, so the
    window and every other tab go on working; each tab loads on its own,
    with a spinner in its tab and a bar under the toolbar, and **Esc** (or
    **Stop**, where Reload was) stops it. A page **shows as it arrives**:
    once its first part is in (and the style sheets found so far), then
    more as the rest comes. Browser keeps the files pages use (an **HTTP
    cache**, in memory and in `/data/Browser/cache`, up to 64 MB) for as
    long as their sites say, and asks a site whether a file that may have
    changed has (`ETag`, `Last-Modified`), so pages come faster the next
    time; `genesis://cache` says how much is kept, and clears it.
    **Cookies** work, so sites keep you signed in and remember your
    settings: each site gets back only its own, and only with its pages
    (never with pictures from other sites, which is how sites track people
    across the web). Sites can't set them for domains they aren't in, and
    the SameSite and Secure rules are kept. `genesis://cookies` lists the
    sites with cookies, to remove one or all; those meant to last are kept
    in `/data/Browser`, the rest go when Browser closes.
    A page that marks its main content (Wikipedia's articles, say) shows
    just that, without the site's menus. Pictures (PNG, JPEG and GIF)
    come in after the page, several at once, while you read; the status
    bar counts them (Wikipedia's article on cats: its 40-odd pictures in a
    few seconds). **Style sheets count**: a page with them is drawn in its
    own colours on its own background, as in Chrome (others keep Genesis's
    look). Browser reads the page's `<style>`s and the sheets it links to
    (and `@import`s), with `@media` (the window's width, dark or light),
    CSS variables (`var()`), and the cascade's rules (specificity,
    `!important`, the `style` attribute, inheritance). What they decide:
    what's hidden (`display: none`, `visibility`, text only for screen
    readers), what's a block and what runs on in a line (a menu's items),
    bold, italic, sizes, colours, backgrounds, centred or right-aligned
    text, underlines, capitals and list bullets. And **pages are laid out
    as boxes**, as in Chrome: margins, padding, borders and rounded
    backgrounds; widths, maximum widths and columns centred by auto
    margins; flexbox rows and columns (growing, shrinking, wrapping, gaps,
    `justify-content`, `align-items`); grids; tables, with columns as wide
    as their contents need; inline boxes (tags, buttons); and pictures and
    fields at their CSS sizes. **Floats** and **positioned boxes**
    (relative, absolute, fixed and sticky) go where Chrome puts them,
    layered by `z-index`, and boxes with `overflow` scroll on their own
    (the wheel scrolls the box under the pointer first). Pages' scripts
    can **measure the page**: `getBoundingClientRect`, `offsetWidth` and
    the rest, `getComputedStyle`, `matchMedia`, scrolling, and
    `ResizeObserver` and `IntersectionObserver`. Old pages' attributes count too (`bgcolor`,
    `width`, `align`, `<center>`, `cellpadding`, `<font>`), so Hacker News
    looks like itself. The **Reader** button beside the address (or
    Alt+R) shows a page as a reader view instead: just its main text, in
    one column; pages without style sheets always show that way.
    **Pages' scripts run**, on Genesis's own JavaScript engine: the page is
    read into a tree (a DOM) that scripts change through `document`
    (`getElementById`, `querySelector`, `createElement`, `textContent`,
    `innerHTML`, `classList`, `style`, attributes and the rest). Clicks,
    buttons and forms go to the page's scripts first
    (`addEventListener`, `onclick`, `preventDefault`), their timers run
    while the page is shown, and what they change shows at once. Scripts
    the page links to are fetched too, all at once (up to 32, of up to 1
    MB each), and so are those its scripts add (`<script src>`).
    Scripts **load data** the way they do in Chrome: `fetch` (with
    `Request`, `Response`, `Headers`, `Blob`, `AbortController`),
    `XMLHttpRequest` (its `progress`, `abort` and `timeout` too), `URL`,
    `URLSearchParams` and `FormData`, answered later, through the page's
    event loop, while the page goes on; bodies read as text, JSON or a
    `Blob` (an `ArrayBuffer` too, once the engine has typed arrays).
    **WebSockets** work (`ws://` and `wss://`, through Genesis's own TLS),
    text and binary. All under the same rules: another
    site's answer only if it allows it (CORS, with preflights), cookies
    only to the page's own site unless the script asks and the site
    allows, nothing from an HTTPS page to HTTP, and nothing from a site on
    the internet to your local network. `document.cookie` works, without
    the HttpOnly cookies sites keep from scripts.
    **Ctrl+J** shows what they logged, and their errors; the status bar
    says when there were some. A page that's only put together by scripts,
    which can't do it here, says so, instead of showing nothing.
  - **YouTube in Browser:** YouTube's pages are a script and data, so
    Browser reads the data: search results, channels and playlists show as
    a list of videos with their thumbnails, channel, views, age and length,
    and a video's page shows its picture, figures, description (with its
    links) and what to watch next. Type **yt** and some words in the
    address bar to search YouTube (`yt lofi music`). Videos don't play yet.
  - **Notes:** a text editor. Type, select with the mouse (double-click
    selects a word) or with Shift and the arrow keys, and copy, cut and
    paste with Ctrl+C, Ctrl+X and Ctrl+V; Ctrl+Z undoes. Long lines wrap.
    Type a name and press **Save** (or Ctrl+S) to save it to `/data`;
    **Open** (Ctrl+O) lists the notes there, and `notes ideas.txt` opens
    one from the terminal. Closing with unsaved changes asks whether to
    save them.
  - **Photos:** shows pictures (PNG, JPEG, GIF and BMP files), fitted to
    the window. The arrow keys, or **←** and **→**, go through the
    pictures in the folder. The mouse wheel or **+** and **-** zoom,
    **0** fits the picture again and **1** shows it at its real size.
    Drag a big picture to move around it. Double-clicking a picture in
    Files opens it here.
  - **Calculator:** adds, subtracts, multiplies and divides, with the
    mouse or the keyboard (digits, `+ - * / %`, Enter for the answer,
    Backspace, Esc to clear). Pressing **=** again repeats the last step,
    and `200 + 10%` means 200 plus 10% of 200.
  - **Video:** plays VP9 and AV1 video with Opus sound from WebM (and
    IVF) files,
    fitted to the window: `video clip.webm` in the terminal, or a file
    from the web (`video http://host/clip.webm`): a WebM plays as it
    downloads, about 12 seconds ahead, and can jump anywhere in it.
    Space plays and pauses, **←** and **→** jump 5 seconds, **Home** goes
    back to the start, and a click on the bar under the picture jumps
    there; the sound card keeps time and the picture follows it. `video
    --bench clip.webm` decodes as fast as it can and says how fast.
    Double-clicking a `.webm` (or `.ivf`) file in Files opens it here.
    YouTube itself is the goal: [docs/video.md](docs/video.md) says where
    each stage stands.
  - **Paint:** pick a colour and a brush from the toolbar and drag to
    paint. **C** clears, **S** saves the picture as `painting.bmp` in
    `/data`, and **1** to **3** pick a brush.
  - **Bounce:** balls bouncing about 50 times a second. Click or press
    **Space** to add a ball, and **C** to start over.
- **The keyboard** types into the window in front. **Alt+Tab** switches
  windows, and **Alt+F4** closes the one in front. With the **Windows
  key**: on its own it opens Start; **+ arrows** snap windows, **+ Tab** opens Task View, **+ A** Control Center, **+ N** notifications, **+ S** search, **+ D**
  shows the desktop (and again brings the windows back), **+ E** opens
  Files, and **+ L** locks the computer.
- **Sound.** Genesis plays a short chime of two soft bell tones when it
  starts. **Settings → Sound** sets the volume, turns the chime off, and
  plays a test sound.
- **The network.** Genesis gets an address from the network by itself
  (DHCP). In the terminal, `net` shows the connection, `ping 10.0.2.2`
  checks the router answers, `dns example.com` looks a name up, and
  `fetch https://example.com` downloads a web page. HTTPS is Genesis's own
  TLS: 1.3, or 1.2 for sites that haven't moved on (`fetch` says which). It
  checks the site's certificates up to a trusted root, so a site that isn't
  who it says is refused.
- **Online without a cable: a phone's USB tethering.** Genesis has no
  Wi-Fi driver yet, but it can use a phone's connection (its Wi-Fi or
  mobile data). Plug the phone in with a USB cable, and turn on **USB
  tethering** (Android: *Settings → Network & internet → Hotspot &
  tethering → USB tethering*). Genesis finds it within a second or two,
  says *"Phone sharing its connection (USB, RNDIS) connected"*, and gets an
  address from it; `net` then says *Link: through the phone's Wi-Fi or
  mobile data*. Android phones speak RNDIS; phones and USB network
  adapters that speak CDC Ethernet work too. With a network cable in as
  well, the cable is used and the phone kept in reserve: unplug the cable
  and Genesis switches to the phone by itself. (iPhones use a protocol of
  Apple's own, which Genesis doesn't speak yet.)
- **The firewall.** Genesis runs no servers, so it has no open ports:
  nothing on the network can start a connection to it. Only replies to
  what Genesis asked for get in (a connection it opened, the answer from
  the name server it asked); anything else is dropped without a word, so
  to a port scan the computer isn't there. Pings from other computers are
  ignored too. `firewall` in the terminal shows what's open (each port is
  for one conversation Genesis started) and what's been turned away;
  `firewall pings on` answers pings (saved with the settings).
- **Protections.** Programs run in their own memory and can't reach the
  kernel's or each other's; they can't open Genesis's own folder on the
  data drive (the account and settings), and nothing but the lock screen
  and Settings can change the account. Passwords are stretched with
  600,000 rounds of PBKDF2-SHA256 (with the processor's SHA instructions
  when it has them and they pass a check at startup), and only a check
  value made from that (an HMAC) is kept (older accounts are brought up to
  date at the next unlock); wrong guesses make the lock screen wait longer
  and longer. The password typed is wiped from memory once checked.
  Started from a USB stick, the lock screen waits for the stick's data
  drive to come up rather than starting unlocked.
- **Secure Boot.** The bootloader is signed with Genesis's own key, so with
  that key enrolled once (in MokManager, through the shim Ventoy starts
  with), the PC starts Genesis with Secure Boot on, and Windows stops
  forgetting its PIN. The bootloader then checks the kernel and every
  program against a list of their hashes signed with the same key: with
  Secure Boot on, a changed kernel doesn't start, and a changed or added
  program is left out. See [docs/secure-boot.md](docs/secure-boot.md).
- **Encrypted files.** In Settings, Account, **Encrypt my files** (with
  your password) seals every file on the data drive with ChaCha20-Poly1305,
  and every file written after; reading opens them again, so apps don't
  notice. The key is random, kept on the drive sealed with a key made from
  your password, and opened only when you sign in, so someone with the
  drive (or the stick) can't read your files, and a changed file is
  noticed. Genesis's own folder (the account and settings) and the boot
  files stay readable, so the PC can start and show the lock screen. If you
  forget the password, the files can't be opened: there's no way round it.
  Files' names and sizes aren't hidden. Drives and USB devices are checked before anything on them is
  trusted, so a crafted stick can't crash Genesis or reach outside its own
  folders. Where the processor has them, SMEP and UMIP are on (the boot
  log says).
- **Smoothness.** The heaviest drawing (frosted glass, fading popups in
  and out, dimming the screen for Task View, stretching windows as they
  open and close, shadows) uses the processor's SSE instructions, four
  pixels at a time, from hand-written assembly in `gfx/` that gives exactly
  the same pixels as the plain version. `gfxbench` in the terminal times
  each job both ways. On an i7-12650H, frosting a panel the size of the
  launcher takes 0.8 ms instead of 2.3 ms, and dimming the whole screen
  0.95 ms instead of 4.6 ms: SSE is 2.5 to 5 times faster, well inside
  the 6.9 ms a frame lasts at 144 Hz.
  - Only what changed is drawn again, as a few separate rectangles (a
    clock ticking at the top and a cursor blinking in a window don't make
    everything between them be drawn); and what the pointer isn't over
    goes straight to the screen.
  - The shelf keeps its glass from frame to frame while only the
    wallpaper is behind it, so icons lifting under the pointer don't make
    it blur the wallpaper again. Glass that a frame doesn't reach isn't
    blurred at all.
  - Windows wholly hidden behind another aren't drawn, nor the wallpaper
    behind a window that covers what changed: typing in an app that fills
    the screen draws only that app.
  - The apps' icons are read and shrunk on another core while the lock
    screen is up, so the desktop never stops to do it the first time.
  - The PCI bus is scanned once, at startup (tens of thousands of slow
    port reads), so Task Manager opens at once instead of freezing the
    desktop for a tenth of a second.
  - `frames` in the terminal shows how long the desktop took to draw
    since you last asked, part by part (wallpaper, windows, shadows, the
    shelf, the island...), with the longest frame, and how long each app
    took to open; and `.\tests\frames-bench.ps1` measures four everyday
    situations headless. In QEMU on that i7, a frame takes about 0.5 ms
    while the pointer moves along the shelf or drags a window, and the
    first frame after signing in about 4 ms (it was 150 ms while it read
    the icons). In Browser, **Ctrl+Shift+P** says how long its own
    drawing took (in the status bar and the terminal).
- **Scrolling.** The mouse wheel scrolls whatever is under it, three rows a
  notch; two fingers on a touchpad scroll a row at a time, and a flick
  carries on, slowing, until a finger lands. Browser glides to where the
  wheel sends it rather than jumping, and draws once for a burst of
  pointer movement rather than once per movement. Page Up and Page Down
  scroll too, including back through the terminal's last 1,000 lines, boot
  log included.
- **Files.**
  - Click to select, double-click to open: a folder opens, a text file
    opens in Notes, a picture in Photos, and a program (`.elf`) runs.
  - The toolbar makes a **New folder** (then type its name), **Renames**,
    **Copies** and **Pastes** (folders with everything in them; paste
    into another folder, or the same one for a copy), and **Deletes**
    (press it twice: the first press asks).
  - By keyboard: arrow keys to move, Enter to open, Backspace to go up a
    folder; **Ctrl+N** new folder, **F2** rename, **Ctrl+C** copy,
    **Ctrl+V** paste, **Delete** delete, **Esc** cancels.

![The launcher, grown out of the island: search, the apps and every other program](docs/start-menu.png)

![Control Center: network, dark mode, Focus, the firewall, brightness and volume](docs/control-center.png)

![Task View: every window side by side](docs/task-view.png)

![Search: apps, settings and files as you type](docs/search.png)

![The Dynamic Island opened by pointing at it: the time, the network, the volume](docs/island.png)

![Settings](docs/settings.png)

![Light mode](docs/light-mode.png)

![Shutting down: Notes asks to save, and the island waits for it](docs/shutting-down.png)

![Notes and Photos snapped side by side, with Calculator in front](docs/snap.png)

![Files, with its toolbar for organizing](docs/files-organize.png)

For automated tests, `-Type` also takes these steps. A screenshot is saved
as `target\name.png`.

- mouse: `@move dx dy`, `@click`, `@doubleclick`, `@down`, `@up`,
  `@wheel n`
- keys: `@key name`, using QEMU's key names such as `pgup` or `alt-tab`
- screenshots: `@shot name`
- pauses: `@wait seconds`
- QEMU monitor commands: `@monitor command` (the replies go to
  `target\monitor.log`)

Headless runs record the sound to `target\audio.wav`, and use a data disk
of their own (`target\test-data.img`), so tests never touch your account or
files. Tests that sign in use the account in `tests/test-account.txt`, which
only ever exists on that test disk. That file isn't in the repository: on a
fresh copy, make the account at the test disk's first boot and write its
name and password there.

If the OS shuts down or restarts during a test, QEMU closes and the test
ends there.

The virtual PC has two disks. The boot drive (`/boot`) is read-only. The
data disk (`/data`) is a 128 MiB file, `target\data.img`, that keeps its
contents between runs. The first time, it's blank: type `format sata1` to
set it up.

Click inside the QEMU window so it receives your keystrokes, then try these
commands:

- `help` lists every command.
- `run hello` runs an app in user mode.
- `run counter &` runs an app in the background while you keep typing.
- `run crash` runs an app that misbehaves. The OS stops it and carries on.
- `ps` lists running threads and the core each is running on (threads an
  app started for itself are marked `+`); `kill 6` ends the program
  running as thread 6, every thread of it.
- `cpus` lists the CPU cores and what each one is running.
- `mem` shows memory use.
- `spin 5` keeps every core busy for 5 seconds while the shell stays
  responsive.
- `shutdown` turns the computer off; `reboot` restarts it.
- `ls`, `cd`, `cat`, `write notes.txt Hello`, `cp`, `rename`, `mkdir` and
  `rm` work with files. `cp` copies folders too, and `rm -r` deletes a
  folder with everything in it.
- `disks` lists disks and partitions; `lspci` lists the hardware on the
  PCI bus.
- `js` runs JavaScript, on Genesis's own engine: on its own it's a console
  (type some, press Enter, see the result; `.exit` leaves), and
  `js script.js` runs a file. It runs modern JavaScript: classes (fields,
  private names, static blocks), generators, `async`/`await` (which
  suspends, as in browsers), async generators and `for await`,
  destructuring, spread, `?.` and `??`, tagged templates, labels,
  getters and setters, BigInt, Proxy and Reflect, Symbol and iterators,
  Map, Set, WeakMap and WeakRef, typed arrays, ArrayBuffer and DataView,
  regular expressions (lookarounds, named groups, `\p{...}` Unicode
  properties), Date, JSON, Intl basics, promises and
  timers. Browser runs pages' scripts with the same engine.
- `net`, `ping`, `dns` and `fetch` use the network (see above). `wifi`
  says which Wi-Fi card the PC has, which firmware file it would run,
  whether that's on the boot drive, and what it and its radio settings
  hold. On an AX211, `wifi start` (or a click on Control Center's Wi-Fi
  tile) starts the card with its firmware and radio settings, sets the
  firmware up as a station, scans the 2.4 and 5 GHz channels, lists the
  networks it heard (name, channel, security, signal), writes down each
  step (in the hardware report too), and stops the card again.
  `fetch https://example.com/cat.jpg cat.jpg` saves what it downloads.
- `battery` shows the battery and charger, and what the firmware's AML
  did: whether ACPI mode was on, the embedded controller, each event
  (`_Q11`, say) and what it told which device.
- `report` saves the hardware report (also saved by itself at every start)
  to `/data/genesis/hardware-report.txt`: the boot log, every device, the
  disks, the network and the touchpad search, for reading on another PC.
  Each line of the boot log there (and on the serial port) says when it
  happened, in seconds since the kernel started, to show what makes
  starting slow.
- `cp /boot/genesis/programs/counter.elf counter.elf`, then
  `run counter.elf`, installs an app on the data disk and runs it from
  there.
- Type an app's name to run it, with arguments after it:
  - `wc notes.txt` counts lines, words and bytes.
  - `journal Bought milk` adds an entry to `journal.txt`, which stays on
    disk between restarts.
  - `tree` draws the current folder (or `tree /boot`) as a tree.

![Apps using files](docs/file-apps.png)

![Files on the data disk](docs/files.png)

QEMU emulates a PC with 4 cores; change `-smp 4` in `run.ps1` for more or fewer.

![Four cores at work](docs/multicore.png)

### On a real PC

**[docs/real-hardware.md](docs/real-hardware.md)** has the steps, and what
to expect. In short:

```powershell
.\make-usb.ps1 -Drive E:        # put Genesis on a FAT32 USB stick (asks first; erases nothing)
.\install-dual-boot.ps1         # later, as administrator: add Genesis to this PC's boot menu, next to Windows
.\install-dual-boot.ps1 -Uninstall
```

Genesis is signed, so Secure Boot can stay on once its key is enrolled
([docs/secure-boot.md](docs/secure-boot.md)); or turn Secure Boot off in
the PC's firmware setup. Either way, have your BitLocker recovery key to
hand. On a real PC
Genesis keeps your account and files on a FAT32 drive or partition named
**GENESIS**: the stick itself, if `make-usb.ps1` names it that (it offers),
or a partition on the SSD. Every other drive it finds (such as Windows' EFI
partition) it only reads. USB drives show up when they're plugged in, and go
when they're taken out.

It has run on one real PC so far, an HP Victus 15: Secure Boot, the screen,
keyboard, USB, NVMe, Ethernet, sound and the touchpad all came up (Wi-Fi
has no driver yet). To try the same situations in QEMU first:

```powershell
.\run.ps1 -Laptop      # boots from a USB stick, with an NVMe SSD, a USB keyboard and mouse, and no SATA disks
.\run.ps1 -Laptop -Stick stick.img   # ...from a stick image of your own in target\ (a GENESIS one keeps the account)
.\run.ps1 -Nvme        # adds an NVMe SSD (target\nvme.img)
.\run.ps1 -Usb         # adds a USB controller, keyboard and mouse
.\run.ps1 -Laptop -Hub # ...with the keyboard, mouse and stick plugged into a USB hub
.\run.ps1 -Cpus 16     # 16 processor cores, as an i7-12650H has
.\run.ps1 -CpuFeatures '+sha-ni,+ssse3,+sse4.1'   # a processor with SHA instructions, for the fast password hashing
.\run.ps1 -Tether      # no network card: online through a USB network device instead, as from a phone's USB tethering
```

If the project path is longer than 100 characters, the build folder is
`%LOCALAPPDATA%\genesis-os\target` instead of `target\`, because Windows build
tools fail on very long paths.

## Project layout

| Folder | What it is |
|---|---|
| `boot/` | The bootloader: a UEFI app that loads the kernel and apps (checking them against their signed list, `verify.rs`), then hands over the machine |
| `kernel/` | The kernel |
| `common/` | Code the bootloader and kernel share: boot info, ELF reader, page tables, address layout |
| `fonts/` | Google's Noto fonts (`fonts/noto`, under the SIL Open Font License: Latin, Greek and Cyrillic upright and italic, monospaced, Devanagari, Gurmukhi and Arabic), copied to the boot drive for programs; and Noto Sans turned into glyph bitmaps at build time, with `text/`, for the desktop and apps |
| `text/` | Text in any size and the world's scripts, all our own: an OpenType and TrueType reader (TrueType and CFF outlines, variable fonts), an anti-aliased rasterizer, shaping (OpenType's GSUB and GPOS, with Arabic and the Indic scripts: Devanagari, Gurmukhi and the rest), the Unicode Bidi algorithm and line breaking, font fallback, and a glyph cache. Its Unicode tables are generated from Unicode's own data (`text/tools/unicode.py`). Tested on the build machine with `cargo test -p genesis-text --release`: glyphs against FreeType's, shaping against HarfBuzz's, and Unicode's own conformance tests when the data is present. `textdemo` shows it in Genesis |
| `tools/secureboot/` | `genesis-sign`, Genesis's own signing tool (for the build machine): Authenticode signatures for EFI programs, and the signed list of the kernel's and programs' hashes; `make-key.ps1` makes the key. `secureboot/` holds the key's certificate |
| `aml/` | An interpreter for AML, the bytecode in a PC's ACPI tables: loads the DSDT and SSDTs into a namespace (devices, methods, names, operation regions and their fields) and runs methods, reaching the hardware through a handler (memory, I/O ports, PCI configuration space, the embedded controller). Also what a battery's `_BIX`, `_BIF` and `_BST` mean (`battery`). Code outside methods that fails while loading is skipped term by term, and it measures its own stack (about 700 bytes a level of nesting). Tested on the build machine with `cargo test -p genesis-aml`, on AML put together by hand; `cargo run -p genesis-aml --example battery -- dsdt.aml` runs a PC's own tables (on Windows the DSDT is in the registry) with a pretend embedded controller. On the Victus's 480 KB DSDT: 6,612 objects in 15 ms, nothing skipped |
| `gfx/` | The desktop's pixel maths on whole rows (mixing, tinting, stretching, shrinking, blurring), in plain Rust and in SSE2 assembly that zeroes the vector registers when done. Tested on the build machine with `cargo test -p genesis-gfx`, which checks the two give exactly the same pixels |
| `wifi/` | Wi-Fi's hardware-free half: which Intel Wi-Fi card a PC has (from its PCI ID and its own registers), which firmware file that chip runs, reading such a file and its radio settings (`.pnvm`), the memory layouts for starting an AX210-family card, commands to its firmware and what it sends back (`transport`), setting it up and scanning (`setup`, `scan`), sending frames (`tx`), joining a network and what the firmware is told along the way (`join`, `station`), 802.11 frames (`ieee80211`), and WPA2-Personal: SHA-1, the passphrase into keys, AES key wrap and the 4-way handshake (`sha1`, `wpa`). Tested on the build machine with `cargo test -p genesis-wifi`, against Python's crypto libraries, RFC 3394 and IEEE 802.11's examples, and on the AX211's real files when they're in `firmware\iwlwifi` |
| `firmware/` | Intel's Wi-Fi firmware for the AX211, from linux-firmware (`firmware/README.md` says where from, its hashes and its licence). The build copies it to `genesis\firmware` |
| `hid/` | The touchpad driver's hardware-free half: HID report descriptors, touch gestures, and finding touchpads in the ACPI tables. Tested on the build machine with `cargo test -p genesis-hid` |
| `image/` | Reading pictures, all our own: PNG (with DEFLATE), JPEG (baseline and progressive), GIF, BMP and WebP (lossy, lossless, with alpha, and animated, composited as libwebp does), and SVG through `svg/`; and writing PNGs (DEFLATE with LZ77 and the fixed codes), for screenshots. Tested on the build machine with `cargo test -p genesis-image` against Pillow's decoding of the same files (`image/testdata/make.py` and `make_webp.py` make them), and the PNGs it writes read back exactly, by Pillow too |
| `svg/` | SVG pictures drawn at any size, all our own: a forgiving XML reader, CSS (`<style>` rules, the `style` attribute, inheritance, `var()`), paths (every command, arcs included), the shapes, `use` and `symbol`, `viewBox`, transforms, strokes (joins, caps, dashes), gradients, patterns, clip paths and masks, filters (blurs, drop shadows, colour matrices, blending) and embedded pictures, with an anti-aliased rasterizer. Tested on the build machine with `cargo test -p genesis-svg --release`, against Microsoft Edge's rendering of the same files (`svg/testdata`) |
| `video/` | Video, all our own: a VP9 decoder (profile 0, 8-bit 4:2:0: every block size, intra and inter prediction, the transforms, the loop filter, tiles, scaled references) and the WebM and IVF containers. Its constant tables are generated from libvpx's source (`video/tools`). Tested on the build machine with `cargo test -p genesis-video --release` against all 341 of libvpx's VP9 test vectors (every frame's MD5 must match), and on 808 damaged packets it must refuse without crashing |
| `av1/` | An AV1 decoder, all our own and following the specification's decoding process: the three profiles, 8, 10 and 12-bit, every chroma format, every coding tool, the filters (deblocking, CDEF, loop restoration, super-resolution, film grain), tiles on threads, and Annex B. Its tables are generated from the specification's source (`av1/tools/gen_tables.py`). Tested on the build machine with `cargo test -p genesis-av1 --release` against libaom's 242 test vectors (every frame's MD5 must match) and, when present, the Argon conformance suite's 2,763 streams; damaged packets must be refused without crashing. Exact, but not fast yet |
| `audio/` | Sound formats, our own: an Opus decoder (RFC 6716 with RFC 8251's updates: SILK, CELT and hybrid, stereo, multistream), in fixed point. Tested on the build machine with `cargo test -p genesis-audio --release` against the official Opus test vectors, with the RFC's own quality measure |
| `media/` | Video and sound in web pages, without the hardware (not wired into Browser yet; see `docs/media.md`): the HTML media element's model (`<video>`, `<audio>`: ready and network states, playing, pausing, seeking, `buffered`, `seekable` and `played`, and their events in the HTML spec's order), Media Source Extensions (`MediaSource` and `SourceBuffer`: the coded frame processing algorithm, removal, eviction, `timestampOffset`, append windows, segments and sequence modes, `changeType`) and the byte streams they read: WebM, and fragmented MP4 with `vp09`, `av01` and `Opus` tracks. Tested on the build machine with `cargo test -p genesis-media --release`: test clips cut into DASH-style segments (and rewritten as fragmented MP4) are appended in pieces of every size and must give back every frame; decoded through MSE they must match the clips decoded directly; 328 of libvpx's 331 WebM vectors must give libvpx's MD5s through MSE (the other 3 can't start through MSE at all, and must fail in the expected way); and Chromium's own MSE test files (fetched separately) must buffer what Chromium's tests expect and play sound whose Chromium audio hash matches theirs |
| `calc/` | Arithmetic for Search's answers: numbers, `+ - * / % ^`, brackets. Tested on the build machine with `cargo test -p genesis-calc` |
| `web/` | The Browser's hardware-free half: addresses, HTTP responses, cookies (keeping them, and which to send where), reading HTML into a tree (a DOM, built the way browsers build it, with CSS selectors), style sheets and each element's style (the cascade, `@media`, `var()`), laying the page out as boxes (`boxes`: block and inline layout, flexbox, grid, tables), the tree into a reader view's document (forms included), running the page's scripts (`document`, elements, events, `window`, timers) and their requests (`fetch`, `XMLHttpRequest`, `WebSocket`, under CORS; `network`: kept in flight and answered later, through the event loop), the HTTP cache's rules (`cache`: freshness, revalidation, `Vary`, size limits), WebSockets' handshake and frames (`websocket`), laying it out in lines, what a form sends and where, a JSON reader (without recursion, so deep nesting can't overflow a stack), and reading YouTube's pages from their data. Tested on the build machine with `cargo test -p genesis-web` |
| `http/` | HTTP/1.1 for streaming downloads, hardware-free: a program's request checked (nothing in it can add headers) and written out, and an answer read as it arrives (its head, then its body framed by a length, by chunks or by the connection closing), and whether the connection may carry another request; and upgrading a connection to a WebSocket (101 Switching Protocols), after which its bytes pass both ways. Tested on the build machine with `cargo test -p genesis-http` |
| `tls/` | TLS 1.3 and 1.2 and their cryptography, all our own: SHA-2, HMAC, HKDF and the TLS 1.2 PRF, PBKDF2 (for Genesis's passwords, with the processor's SHA instructions where it has them), AES-GCM, ChaCha20-Poly1305, key exchange on X25519, P-256 and P-384, RSA and ECDSA (P-256, P-384) signature checks, X.509 certificates and chains, and the trusted roots (`tls/roots`, exported by `tools/export-roots.ps1`). Tested on the build machine with `cargo test -p genesis-tls` against published test vectors, signatures made by Windows, and values from OpenSSL (`tls/src/testdata/tls12.py`); `cargo run -p genesis-tls --example get -- xkcd.com` tries the client against a real server |
| `user/` | `genesis`, the library every app uses: system calls, `println!`, files, memory, the clipboard, windows, the app toolkit, threads (`thread`), locks (`sync`: futexes, `Mutex`, `Condvar`), what the processor can do (`cpu`), entry point |
| `js/` | Genesis's JavaScript engine: scripts and modules are read into a syntax tree (with the language's early errors), their names resolved, compiled to bytecode and run by a register machine, with objects kept by shape and inline caches, and the built-in objects. JavaScript calls don't use the program's stack, so recursion can go 10,000 deep; reference counting plus a cycle collector frees memory. About 90 times faster than the tree-walking interpreter it replaced (`js/bench/RESULTS.md`), and it passes 91% of test262's language and built-in tests that it runs (`cargo run -p genesis-js --release --example test262`, driven by `js/tools/test262.py`). Tested on the build machine with `cargo test -p genesis-js`; lodash, Preact and React give the same output as Node (`js/tests/libs`) |
| `programs/` | Apps. Every folder here is built and put on the boot drive |

Inside `kernel/src/`:

| File | What it does |
|---|---|
| `main.rs` | Startup sequence |
| `console.rs` | Screen driver: pixels, text, scrolling, crash output |
| `serial.rs` | Serial port, for debug output to the host PC |
| `cpu.rs` | Wrappers for low-level CPU instructions |
| `gdt.rs` | Each core's segment table and task state: kernel and user segments, emergency stack |
| `smp.rs` | Multi-core: each core's own state, and starting the other cores |
| `interrupts.rs` | Interrupt table, crash screen, stopping crashed apps |
| `acpi.rs` | Reads the firmware's ACPI tables to find CPU cores and interrupt controllers, how to turn the PC off, and where its events are (the AML in them runs in `laptop.rs`) |
| `apic.rs` | The APIC interrupt controllers and their timer |
| `keyboard.rs` | PS/2 keyboard driver, and the controller it shares with the mouse |
| `mouse.rs` | PS/2 mouse driver |
| `i2c.rs` | I2C through the DesignWare controllers in Intel chipsets (waking them, and giving them a register address if the firmware left them without) |
| `touchpad.rs` | Touchpads on I2C (HID over I2C): finding one (three tries, a stuck bus started again at standard speed), switching it to report fingers, and reading it |
| `wifi/` | Wi-Fi cards: which one, which firmware it runs, and whether that's on the boot drive (reading its registers only). Turned on, a thread of its own runs the card: `card.rs` starts an AX211 with its firmware and radio settings, sends its firmware commands (reading its error log if it stops) and send queues, sets it up as a station and scans; `card/join.rs` joins a network (the channel, the router as a station, authentication, association, WPA2's keys), moves frames between the card and the network stack, and leaves. Starting and scanning work on the Victus; joining is waiting to be tried there; `memtest` checks its memory layout |
| `laptop.rs` | A laptop's own hardware, through its firmware's AML: loads the tables, turns ACPI mode on, tells the firmware the embedded controller is ready (`_REG`) and runs its start-up as Windows would; then, every 50 ms, runs the `_Qxx` method the embedded controller asks for and acts on what it tells devices (brightness keys, the battery, the charger), watches the power button, and reads the battery every 15 s |
| `ec.rs` | The embedded controller: reading and writing its 256 bytes, and asking what happened, through its two I/O ports |
| `keychain.rs` | Secrets kept for you (Wi-Fi passwords), sealed on the drive with ChaCha20-Poly1305 under a key from your password's PBKDF2, opened at sign-in, sealed again when the password changes |
| `rtc.rs` | The real-time clock: the date and time |
| `gui/surface.rs` | Off-screen pictures: smooth rounded shapes, lines, shadows, text, copying, frosted glass; whole rows go through `gfx/` with SSE (interrupts off while it runs) |
| `gui/theme.rs` | "Glass": the colours (dark or light, one accent of four) and the tints of frosted glass, looked up as the desktop draws |
| `gui/settings.rs` | The user's settings: kept on disk, changed by the Settings app, applied live |
| `gui/icons.rs` | Icons: the painted pictures from `assets\icons`, or drawn from shapes; cached at each size |
| `gui/assets.rs` | Reading the pictures in `genesis\assets` on the boot drive, and stretching a wallpaper to the screen |
| `gui/anim.rs` | Springs: how everything on the desktop moves, in fixed point, stepped by the timer |
| `gui/cursor.rs` | The mouse pointer, drawn once with smooth edges and a soft shadow |
| `gui/wallpaper.rs` | The wallpapers (Aurora's glows of colour, a contour map of invented terrain, dots, plain), and the blurred title-bar glass made from them, drawn on a thread of their own when the look changes (then faded in), so the desktop never waits for it; the other appearance isn't kept ready, as that's two screens' worth of memory. The blurred backdrop for the lock screen and Task View is made when they open and let go after, as it's a whole screen's worth of memory |
| `gui/desktop.rs` | Window manager and compositor: windows and their animations, the pointer; redraws only what changed (and any glass it touches) |
| `gui/desktop/bar.rs`, `island.rs`, `dock.rs`, `start.rs` | The capsules along the top, the Dynamic Island, the shelf and the launcher |
| `gui/splash.rs` | The boot animation: the mark rising (six pictures from `kernel/splash`, built into the kernel, fading into each other) and a bar filling as Genesis starts, drawn by a thread of its own |
| `gui/apps.rs` | Terminal, Files (with file operations), text viewer, About |
| `gui/taskman.rs` | Task Manager: processes (with End task), performance graphs, every thread, and the hardware; from counters the kernel keeps (ticks per thread and core, pages per program, bytes through disks and the network card) |
| `gui/client.rs` | Windows for apps: pixels shared with the app (resized with the window), and the events sent to it |
| `pci.rs` | Finds devices on the PCI bus |
| `ahci.rs` | SATA disk driver (AHCI): reads and writes sectors by DMA |
| `nvme.rs` | NVMe SSD driver: admin and I/O queues, reading and writing a page at a time |
| `usb.rs` | USB through xHCI: finding devices (and noticing them come and go), boot-protocol keyboards and mice, USB sticks and drives (SCSI over bulk-only transport), hubs (up to five deep), and phones sharing their connection (RNDIS and CDC Ethernet) |
| `block.rs` | Block devices: disks and slices of them (partitions) |
| `storage.rs` | The disks found, and their partitions (MBR and GPT) |
| `fat.rs` | The FAT16/FAT32 filesystem: read, write, folders, long names, formatting |
| `fs.rs` | Mount points: `/boot` (read-only), `/data` (volumes labelled GENESIS), `/disk1`... (anything else, read-only) |
| `accounts.rs` | The user's account: name, and a check value made from the password's salted PBKDF2 |
| `vault.rs` | Encrypted files: the file key (sealed with a key from the password, opened at sign-in), sealing files as they're written and opening them as they're read, and sealing the files already there |
| `crypto.rs` | SHA-256, HMAC and PBKDF2 (from `tls/`, with the processor's SHA instructions if it has them), checked against test vectors at boot |
| `random.rs` | Random numbers (RDRAND where there is one, mixed with the clock) |
| `hda.rs` | HD Audio driver: codec commands, finding the output path (to speakers and headphones before HDMI), the playback stream; Intel's own controller first, its "Smart Sound" DSP included |
| `audio.rs` | The mixer: programs' sound queues, volume, the startup chime |
| `e1000.rs` | Intel e1000 network card driver |
| `rtl8168.rs` | Realtek RTL8111/8168 network card driver (the wired network in many laptops) |
| `report.rs` | The hardware report saved to the GENESIS drive |
| `net/` | TCP/IP: Ethernet, ARP, IPv4, ICMP, UDP (`mod.rs`, which also switches between a cable and a phone), DHCP, DNS (answers kept for their lifetime, up to 5 minutes) and TCP with HTTP (GET and POST, and unpacking gzip); apps' streaming downloads and the connections kept open for them, up to 6 per server (`stream.rs`), which can also switch to a WebSocket and then carry bytes both ways |
| `gui/lock.rs` | The lock screen (checking the password on a thread of its own), and making the account the first time |
| `files.rs` | Each app's open files: keyboard, screen and files on disk |
| `memory.rs` | Physical memory manager, kernel page tables, kernel stacks |
| `heap.rs` | Kernel heap, so kernel code can use `Box`, `Vec` and `String`. Big allocations (128 KiB and up: whole-screen pictures, photos, window snapshots) get pages of their own, which go straight back when freed, so the heap doesn't stay grown |
| `scheduler.rs` | Threads and preemptive multitasking; apps' own threads (joining, futexes) |
| `vectors.rs` | Each app thread's vector registers (x87, SSE, AVX), saved and loaded on every switch with XSAVE (or FXSAVE) |
| `process.rs` | Apps: address spaces, the program loader, entering user mode |
| `syscall.rs` | System calls, the only way apps can reach the kernel |
| `shell.rs` | The `genesis>` command line |

## How it boots

1. The PC's UEFI firmware runs our bootloader, `EFI\BOOT\BOOTX64.EFI`.
2. The bootloader reads `genesis\kernel.elf` and every app in
   `genesis\programs\` from the boot drive. It loads the kernel into the top
   of the address space with the protections the kernel file asks for: code
   read-only, data not executable.
3. It builds the kernel's page tables, records the memory map, screen and
   ACPI location, leaves the firmware behind and jumps into the kernel.
4. The kernel installs its segment and interrupt tables, takes over memory
   management, starts the heap, and switches from the legacy PIC to the APIC.
5. It starts the scheduler, and the boot code becomes the shell thread.
6. It wakes the other cores. The firmware leaves them asleep. When woken,
   each starts in 16-bit real mode, the mode of 1978's 8086, at a page below
   1 MiB. A small trampoline there (in `smp.rs`) walks it through 32-bit mode
   into 64-bit mode and into the kernel. There the core sets up its own
   tables and timer and starts taking threads.
7. It scans the PCI bus, starts the SATA controller and reads each disk's
   partitions. It mounts the volume holding the kernel at `/boot`
   (read-only, to keep the OS safe) and other FAT volumes at `/data`.
8. It starts the desktop. The console moves into the terminal window, and
   the shell carries on there. If the kernel crashes, the crash report
   still takes over the whole screen.

### Memory layout

| Virtual address | Contents |
|---|---|
| `0x0000_0000_0040_0000` | the running app's code and data (each app has its own) |
| `0x0000_1000_0000_0000` | the app's heap, growing upward as it asks for memory (up to 1 GiB) |
| `0x0000_5000_0000_0000` | the app's windows' pixels, which the desktop reads too (32 MiB per window) |
| `0x0000_7FFF_FFFF_0000` | top of the running app's stack |
| `0xFFFF_8000_0000_0000` | all physical memory (the "direct map") |
| `0xFFFF_C000_0000_0000` | the kernel heap |
| `0xFFFF_E000_0000_0000` | kernel stacks, each above an unmapped guard page |
| `0xFFFF_FFFF_8000_0000` | the kernel itself |

The kernel half is the same in every address space, but apps can't touch it.
Anything not listed, including address 0, is unmapped, so a bad pointer
faults instead of quietly corrupting memory.

## Writing an app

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

The `genesis` library offers:

- `print!`, `println!`, `read_key`, `sleep`, `uptime_ms`, `yield_now`, `exit`
- `args()`: everything typed after the app's name
- `File::open`, `File::create` and `File::append`, with `read`,
  `write_bytes`, `write!` and `close`. Relative paths start from the folder
  the app was started in.
- `list(path, buffer)`, `make_dir` and `delete`
- memory: apps can use `alloc`'s `Box`, `Vec` and `String` (add
  `extern crate alloc;`)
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

`programs/wc`, `programs/journal` and `programs/tree` are short examples.

### Apps with windows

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
from `genesis::gui::fonts`), or
write pixels directly (`0x00RRGGBB` each). `programs/paint` handles the
mouse and saves files; `programs/bounce` animates. `set_title` changes the
window's title, and `guard_close(true)` makes the close button only send
`Close`, so the app can ask before closing.

`set_resizable(min_width, min_height)` lets the user resize, snap and
maximize the window. When they do, the app gets `Event::Resize`: by then
the window's pixels already have the new size (`width()` and `height()`
say what it is), so the app just draws everything again and presents.
Until it does, the desktop keeps showing the old picture.

### The app toolkit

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

### Threads and SIMD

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

Vector code (SSE, AVX2) has to be assembly: apps are built for
`x86_64-unknown-none`, where the compiler has no vector registers, so
`core::arch` intrinsics compile into plain scalar code. Write it as an
`extern "sysv64"` function with `#[unsafe(naked)]` and `naked_asm!`
(which may use every vector register freely), and call it only when
`genesis::cpu::has_avx2()` (or `has_sse41()`...) says so. `programs/simdtest`
does both: AVX2 on several threads, checked against plain code, and every
YMM register checked to survive the thread being switched away.

## Roadmap

| Phase | Goal | Contents |
|---|---|---|
| **0. First boot** ✅ | Boots and draws on screen | UEFI boot, framebuffer console, serial log |
| **1. Kernel foundations** ✅ | A kernel that reacts | Interrupts and exceptions, crash screen, timer, keyboard, physical memory manager, page tables, guarded stacks, heap |
| **2. A real OS** ✅ (NVMe still to do) | Runs programs safely | Our own bootloader, kernel in the top half, read-only kernel code, APIC, preemptive multitasking, user mode, system calls, program loader, crash isolation, multi-core, PCI, SATA disks, MBR and GPT partitions, FAT filesystem with writing, file access for apps, arguments. ⬜ NVMe disks |
| **3. Desktop** ✅ | Something people can use | ✅ Mouse with wheel, clock, compositor, window manager (move, resize, minimize, maximize), keyboard focus, Alt+Tab, terminal with scrollback, System Monitor, file browser, text viewer, windows for apps (graphics system calls), Paint, Bounce, our own look, Glass (a frosted menu bar with a Dynamic Island, a dock that swells under the pointer, a Start menu with search, frosted title bars, springy animations, the Aurora wallpaper, Noto Sans, one set of icons), memory for apps, a clipboard, an app toolkit (buttons, text fields, text areas, lists, dialogs), Notes, Settings (dark or light, accents, wallpapers, pointer speed, clock), redrawing only what changed, End task, Alt+F4, shut down and restart, resizable app windows, snapping, Windows-key shortcuts, file operations in Files, Photos, Calculator, a web browser with pictures (PNG, JPEG, GIF) |
| **4. Real hardware** | Runs on everyday PCs | ✅ Sound (Intel HD Audio, with a mixer), networking (Intel e1000 and Realtek RTL8111/8168, and phones' USB tethering; our own TCP/IP: ARP, IPv4, ICMP, UDP, DHCP, DNS, TCP, HTTP, and HTTPS through our own TLS 1.3 and 1.2), an account with a lock screen and hashed password, NVMe SSDs, USB keyboards and mice (xHCI), USB sticks and drives (plugged in and out while running; a GENESIS stick keeps the account), USB hubs, I2C touchpads (precision touchpads' fingers, with tap to click and two-finger scrolling), timers that work without the old PC chips (CPU crystal, HPET, ACPI PM timer), up to 16 cores, safe mounting (only GENESIS volumes are written), a USB stick maker and a dual-boot installer. ⬜ Trying it on real PCs, Wi-Fi, graphics acceleration, power management |
| **5. Compete** | A reason to switch | Run Windows apps, developer SDK and app store, GPU acceleration, safe atomic updates, our signature feature |

Known limits to fix next:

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
- **USB drives are read 4 KiB at a time**, with the controller polled, so
  big copies are slow. Drives with 4 KiB sectors, and USB card readers with
  several slots, aren't supported yet.
- **The battery and the firmware's keys are new**, and so far tried in
  QEMU (which has no battery: its tables load, and the power button
  works) and against the Victus's own tables on the build machine, not on
  the laptop itself. Genesis looks for the firmware's events every 50 ms
  rather than taking its interrupt, and its AML interpreter doesn't load
  further tables (`Load`) or wait on mutexes (nothing else runs AML). No
  sleep or hibernation yet, and closing the lid does nothing.
- **One account, and encryption hides contents, not names.** With
  **Encrypt my files** on, someone with the drive can't read your files,
  but can see their names, folders and sizes. It's off until you turn it on.
- **Networking is basic.** Intel e1000 cards, Realtek RTL8111/8168 ones
  (whose driver hasn't met a real chip yet: QEMU has no such card; `net`
  shows what it says), and phones' USB tethering (tested with QEMU's RNDIS
  device; not yet with a real phone). **Wi-Fi is new**: on the Victus's
  AX211 the firmware starts, is set up and scans (tried there); joining a
  network (open or WPA2-Personal) and passing data to the network stack
  are written, from Linux's iwlwifi for this firmware's command versions,
  and the 802.11 and WPA2 sides are tested on the build machine, but
  joining hasn't been tried on the laptop yet. Associations are the plain
  (non-HT) kind for now, so Wi-Fi is slower than it could be; WPA3-only
  networks will need SAE.
  TCP is a simple client: what arrives after a lost packet is kept until
  the gap is filled, but what we send that's lost is resent from the
  first byte not acknowledged, its window stops at 64 KB (no window
  scaling or SACK), and the DHCP lease isn't renewed (QEMU's lasts a day).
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
- **Sound is output only**, with no microphone (laptops' microphones need
  Intel's DSP firmware) and no headphone-jack switching: speakers and
  headphones play together.
- **A sleeping core can be slow to wake.** When a thread becomes ready, an
  idle core only notices at its next timer tick, up to 1 ms later. A
  wake-up interrupt would fix that.
- **One lock for all scheduling.** That's fine for a handful of cores; many
  cores would want a run queue per core.
- **Open files live in memory.** A file is read whole when opened and
  written back when closed, which suits small files only (up to 64 MiB).
- **Paint's window stays one size**, since its picture lives in the
  window's pixels. Resizing would need a canvas of its own.
- **Rename stays in the same folder.** Moving a file to another folder is
  a copy and a delete for now.
- **Browser runs most pages, but not yet big sites' apps.** Pages'
  scripts run on Genesis's own bytecode engine, which has no JIT and still
  misses some of the language (it passes 91% of test262), so sites built
  as big JavaScript apps (most big ones) are slow or don't work yet.
  Requests' bodies can only be text, and `FormData` is sent as a plain
  form (not multipart, so no file uploads). Downloads can be up to 64
  MiB, as Genesis's files can. Layout doesn't draw `rotate()`, box
  shadows, outlines or background images; gradients are drawn as a mix
  of their end colours, partial opacity blends only backgrounds and
  borders, transitions and animations jump to their end, grids have no
  named areas or template rows, and tables no `rowspan`. Text comes in
  Genesis's few bitmap sizes and Latin letters only, so other scripts
  show as "?" (`text/` has every size and script, but Browser doesn't
  use it yet). A site whose script hides its plain controls to build its
  own (Wikipedia's search box, say) loses them when that script needs
  more than Genesis has. `localStorage` lasts while the page is open,
  `alert` shows in the status bar, and `confirm` answers no. (YouTube is
  read from its data instead, but its videos don't play there: YouTube's
  own player needs far more of the web than Browser has; see
  docs/video.md.) Pictures are PNG, JPEG, GIF (the first frame), WebP and
  SVG files; SVG written into the page itself (`<svg>` elements) isn't
  drawn. Forms' tick boxes and lists send what the page set, and can't be
  changed yet; boxes for a password show dots, but go over the connection
  like any other answer (fine over HTTPS). Sites that sign you in with
  JavaScript (most big ones) still can't, cookies or not. Which domains
  are public ones (like `.co.uk`) is guessed from their shape, as there's
  no list of them yet. Find only finds words on one line.
- **Photos doesn't read EXIF**, so a phone photo taken sideways shows
  sideways.
- **An app can have at most 16 windows open at once.** A closed window's
  memory is freed straight away, so it can open new ones as it goes.
- **What changed is redrawn as one rectangle.** Two changes far apart in
  the same moment (the clock ticking while a window at the bottom
  repaints) redraw everything between them. A list of rectangles would
  avoid that.
- **The terminal stays dark in light mode**, and Bounce keeps its own night
  sky.
- **Settings can't change the screen size.** The bootloader reads it from
  the boot drive, which Genesis keeps read-only; use `run.ps1 -Resolution`.
- **Apps never give memory back while they run.** Their heap only grows;
  it all returns when the app ends.
- **Notes is a first version.** The scrollbar can't be dragged (the wheel
  and keys scroll), find ignores case for English letters only, and a very
  long note gets slow to edit, because it's laid out again after every
  change. (**Ctrl+F** finds, **Ctrl+H** replaces.)
- **Security is reviewed, not proven.** Every place outside data comes in
  (network packets, websites' TLS, drives and USB devices, programs'
  system calls) has been reviewed and hardened, but some gaps are known:
  a program can still use up the kernel's memory (there are no per-program
  limits yet), SMAP isn't used, a TLS connection the network cuts off
  with a plain TCP close is taken as finished, and certificates with name
  constraints are refused rather than checked.
- **Start shows as many programs as fit.** Past that it says how many more
  there are, and typing finds them; it will need to scroll.
- **The mouse must be captured in QEMU.** The PS/2 mouse reports movement,
  not position, so QEMU has to take over the host mouse. A USB tablet
  driver would let it move freely in and out of the window.
- **There are no pipes yet.** An app's output can't be sent into another
  app or a file.
- **The disk drivers wait by polling.** It holds the disk's lock for the
  whole transfer instead of sleeping until the disk interrupts.

- **Untested outside Genesis.** The FAT32 that Genesis writes hasn't been
  opened with another OS's tools yet.
- **Only one app at a time can wait for the keyboard.**
- **The kernel heap grows but never shrinks.**
- **Programs can't use SSE.** Genesis doesn't save the vector registers
  when it switches threads; it zeroes them, so nothing leaks from one
  program (or the desktop) to another. Programs are built without SSE,
  like the kernel; only the desktop's drawing uses it, with interrupts off.
- **Debug builds of apps are large (about 775 KiB)** because they carry debug
  info. Release builds are much smaller.

Phases 0 to 3 are within reach of a small team. Phases 4 and 5 are the long
haul. Hardware drivers, especially GPUs and Wi-Fi, are where most new
operating systems stall, so that is where we should plan to invest people.

## License

Genesis is free and open source. You may use it under either of these
licenses, whichever you prefer:

- the Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- the MIT License ([LICENSE-MIT](LICENSE-MIT))

Unless you say otherwise, any contribution you send for inclusion in
Genesis is licensed under both, as above, with no additional terms or
conditions.

The Noto fonts in `fonts/noto` are Google's and keep their own license,
the SIL Open Font License (the `OFL-*.txt` files beside them). Intel's
Wi-Fi firmware isn't in this repository; `firmware/README.md` says where
to get it and what its license allows.
