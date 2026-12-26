# Using Genesis

What you see and do once Genesis starts: signing in, the desktop, the apps,
the keys, Settings, Files and the terminal. [Building and
running](building-and-running.md) says how to start it, in QEMU or on a real
PC.

- [Starting](#starting)
- [Signing in](#signing-in)
- [The desktop](#the-desktop)
- [Windows](#windows)
- [Keys](#keys)
- [Task Manager](#task-manager)
- [Settings](#settings)
- [Apps](#apps)
- [Files](#files)
- [The terminal](#the-terminal)

## Starting

While Genesis starts, the screen is black and the Genesis mark rises: a
thin line of light, a white disc coming up over it, then its dim
reflection below. Then come its name and a thin bar that fills as each part
of the system comes up, with what came up last written small beneath it.
The rise is six pictures cut from a storyboard ChatGPT drew
([`docs/concepts/boot-storyboard.png`](concepts/boot-storyboard.png);
`tools/boot-frames.py` cuts and lines them up), each fading smoothly into
the next. The full boot log is in the terminal once the desktop is up (and
in the hardware report). If Genesis crashes while starting, the end of the
log and the error take over the screen instead.

![Starting: the Genesis mark risen, its name and the bar](boot.png)

## Signing in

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
PBKDF2-SHA256 hash of it (600,000 rounds), in `/data/genesis/account.txt`.
**Settings → Account** changes your name or password (leave the new
password empty to sign in without one). Without a data disk there's nowhere
to keep an account, so there's no lock screen either. [Security](security.md)
says more about how the password and your files are protected.

![The lock screen](lock-screen.png)

## The desktop

Genesis then shows a desktop with a terminal and Task Manager. Its
look is called **Glass**, and it's Genesis's own: quiet frosted panels
that show the wallpaper blurred behind them (without pushing its colours
up), soft deep shadows, neutral greys (or near-whites in light mode), and
one flat accent colour, blue by default, for what has your attention. No
glows and no gradients. Everything that grows out of the Dynamic Island is
black, like the island. The wallpaper, **Dunes**, is sculpted sand at
twilight (at dawn in light mode), and the app icons are painted tiles:
pictures in `assets\` (see [assets/README.md](../assets/README.md)), which
Genesis replaces with its own drawings if they're missing. Everything that
moves does it on springs, the way things move on a phone: windows grow in
and shrink away, slide when they snap, and fly into the shelf when
minimized. Switching between dark and light is instant and fades smoothly:
the other look's wallpaper and glass are drawn ahead of time, on another
core. The Genesis mark is a disc cut by a horizon: something rising.

![The Genesis desktop, "Glass"](desktop.png)

### Along the top

There's no bar along the top: two capsules of frosted glass float either
side of the Dynamic Island, with the wallpaper between them. The left one
has the Genesis mark (which opens the launcher) and the name of the app in
front (click it for its window's menu: minimize, maximize, snap, close);
the right one has the battery on a laptop (how full, green with a bolt
while charging, red when nearly empty; click it for the time left), the
network, the volume and the date.

### The Dynamic Island

The Dynamic Island is the black pill at the top in the middle, showing the
time. It grows smoothly into whatever it has to say:

- point at it (or click it) for a glance at the time, the date, the
  battery (how full, and how long it lasts or that it's charging), the
  volume and the open apps. On a PC without a battery, Focus takes the
  battery's place: click it to hold notices back, or let them through.
  Drag the volume slider (or click along it) to set the volume, and
  click the speaker to mute; the mouse wheel over the island or the
  speaker at the top right turns it up and down too;
- while an app opens, it says so, with a spinner until the window
  appears; it also says when a drive is plugged in or taken out, when
  the volume changes, and when Wi-Fi fails. The network itself shows in
  the top bar (`net` in the terminal says more);
- and it grows into the [launcher](#the-launcher).

![The Dynamic Island opened by pointing at it: the time, the network, the volume](island.png)

### Control Center

Click the network or volume icon, or press **Win+A**, for Control Center:
four tiles: the network (on PCs with an AX211, Wi-Fi: it turns Wi-Fi on and
opens the [Wi-Fi panel](networking.md#the-wi-fi-panel), and says when the
cable's what's in use; on others, the cable), dark mode, Focus (Do Not
Disturb: news waits in the notification center instead of the island) and
the [firewall](security.md#the-firewall), sliders for the screen's
brightness (on laptops with Intel graphics) and the volume, and Settings
and Lock. PCs with Bluetooth have a fifth, for keyboards and mice: it opens
the [Bluetooth panel](networking.md#the-bluetooth-panel).

![Control Center: network, dark mode, Focus, the firewall, brightness and volume](control-center.png)

### The notification center

Click the date, or press **Win+N**: this month's calendar, and everything
the island has told you, with the time.

### Search

**Ctrl+Space** or **Win+S** opens a box in the middle of the screen that
finds apps, settings and the files on your data drive as you type; the
arrow keys choose and **Enter** opens. Type a sum (`12*7+3`, `2^10`,
`(4+5)/3`) and its answer comes first; **Enter** copies it.

![Search: apps, settings and files as you type](search.png)

### The shelf

The shelf floats along the bottom: a capsule of glass with the Genesis mark
raised in its middle. Apps that are resting sit to the left of the mark,
and the ones running to its right: open an app and its icon slides across;
close it and it slides back. A short bar under a running app shows it's
open, a longer one in the accent colour marks the app in front. Icons swell
smoothly as the pointer passes over them, and pointing at one shows its
name. Click an app to start it (its icon hops), to bring its window
forward, to minimize it if it's in front, or to bring it back.

### The launcher

Click the mark on the shelf or at the top left, or press the **Genesis
key** (the Windows key), and the island grows down into the launcher, black
like it, with the time still at the top: a search box, the apps, and every
other program. Click an app, or just start typing: it shows what matches,
**Enter** opens the chosen one (the arrow keys choose), and **Esc** shrinks
it back into the island.

![The launcher, grown out of the island: search, the apps and every other program](start-menu.png)

### Restart and Shut down

Restart and Shut down are the round buttons at the bottom right of the
launcher. Click one twice (the first click asks to be sure). Every window
is asked to close first, so an app with unsaved work, such as Notes, can
ask whether to save it. Meanwhile the island says how many apps it's
waiting for, with **Cancel** and **Shut down now**. The disks are flushed
before the power goes. The terminal's `shutdown` and `reboot` work too.

![Shutting down: Notes asks to save, and the island waits for it](shutting-down.png)

### Task View

**Genesis key+Tab**, or right-click the mark on the shelf: every window
glides into a grid over the blurred wallpaper. Click one to bring it
forward, or press **Esc** to put everything back.

![Task View: every window side by side](task-view.png)

### Desktop icons and right-clicking

Desktop icons run down the right edge: the drives, and whatever is in a
`Desktop` folder on your data drive. Double-click to open.

Right-click almost anything: the desktop (a new folder, Terminal, the
wallpaper, hiding the icons), an app on the shelf (its windows, a new
window, minimize, close), the mark on the shelf (Task View, Files,
Terminal, Settings), a window's title bar (minimize, maximize, snap,
close) or a desktop icon.

### Screenshots

**Print Screen** saves the whole screen, **Alt+Print Screen** the window in
front, as a PNG in `/data/Pictures` (named for when it was taken); the
island says when it's saved.

## Windows

- The window in front has a title bar of frosted glass over the
  wallpaper and a deeper shadow; the others sit back, their title bars
  flat.
- Drag a window by its title bar, or resize it by its bottom-right
  corner (the pointer changes there).
- **Snapping.** Drag a window against the left or right edge of the
  screen to fill that half, into a corner for a quarter, or against the
  top to maximize it; a tinted pane shows where it will go. **Snap
  layouts:** rest the pointer on a window's maximize button and pick a
  half, a quarter, a third or the whole screen. Drag it away again and it
  gets its old size back. **Windows key + Left/Right** does the same from
  the keyboard, **Windows key + Up** maximizes, and **Windows key + Down**
  restores (or minimizes).
- A window's buttons are in a small capsule at the right of its title
  bar, drawn as thin lines: minimize (a dash), maximize (a square; two
  when it fills the screen, to put it back) and close (a cross, which
  turns red under the pointer). The title and the app's icon are at the
  left. Double-clicking a title bar maximizes or restores the window.
  **Alt+F4** closes the window in front.
- Some programs draw their own title bar (Windows programs, through
  Wine): their windows have no title bar of Genesis's, only its shadow
  and rounded corners. Their own title bar moves the window when you drag
  it, and its buttons minimize, maximize, restore and close it; their
  edges resize it. Snapping and the Windows key shortcuts work on them as
  on any window.
- If an app stops responding, click its close button again after a few
  seconds and Genesis ends it.

![Notes and Photos snapped side by side, with Calculator in front](snap.png)

## Keys

**The mouse.** Click inside QEMU and it takes over your mouse; press
**Ctrl+Alt+G** to get it back.

**The keyboard** types into the window in front. **Alt+Tab** switches
windows, and **Alt+F4** closes the one in front. With the **Windows key**:
on its own it opens Start; **+ arrows** snap windows, **+ Tab** opens Task
View, **+ A** Control Center, **+ N** notifications, **+ S** search,
**+ D** shows the desktop (and again brings the windows back), **+ E**
opens Files, **+ L** locks the computer, and **+ Space** switches to
typing Hindi or Punjabi. All together:

| Keys | What they do |
|---|---|
| Windows key (the Genesis key) | Start: the [launcher](#the-launcher) |
| Windows key + Left / Right | Snap the window in front to that half |
| Windows key + Up / Down | Maximize; restore (or minimize) |
| Windows key + Tab | [Task View](#task-view) |
| Windows key + A | [Control Center](#control-center) |
| Windows key + N | [The notification center](#the-notification-center) |
| Windows key + S, or Ctrl+Space | [Search](#search) |
| Windows key + D | Show the desktop (again: bring the windows back) |
| Windows key + E | [Files](#files) |
| Windows key + L | Lock |
| Windows key + Space | [Typing in Hindi or Punjabi](#typing-in-hindi-and-punjabi), and back to English |
| Alt+Tab | Switch windows |
| Alt+F4 | Close the window in front |
| Print Screen, Alt+Print Screen | [Screenshot](#screenshots) of the screen, or of the window in front |
| Esc | Close the launcher, or Task View |
| Ctrl+Alt+G | In QEMU: give the mouse back |
| Ctrl+Alt+F | In QEMU: switch between full screen and a window |

[Browser](browser.md#keys) and the [apps](#apps) have keys of their own.

### Typing in Hindi and Punjabi

**Windows key + Space** switches what the keys type: English, then Hindi
(Devanagari), then Punjabi (Gurmukhi), then English again. The island says
which, and while it isn't English the top bar shows **HI** or **PA**
(click it to switch too). The layouts are **InScript**, India's standard
one, with every key where Windows' "Hindi Traditional" and "Punjabi"
keyboards have it: K types क (ਕ), Shift+K ख (ਖ), D the halant ् (੍)
that joins letters, F the vowel sign ि (ਿ); क्ष, त्र, ज्ञ and श्र have keys
of their own (Shift+7, 6, 5 and 8). So **vcmdls** types नमस्ते, and in
Punjabi **mlf m#r Dken** types ਸਤਿ ਸ੍ਰੀ ਅਕਾਲ. Backspace takes back one
letter or vowel sign at a time.

The letters go to apps' text boxes: Notes, Browser's address bar and
pages' forms, Settings. They're shaped as they should be (joined letters,
vowel signs in their places) with the Noto fonts. The terminal, Start's
search, Files and the lock screen keep typing English letters, so your
password always types the same.

### A laptop's keys, battery and power button

The volume keys (and mute) and the brightness keys work wherever you are,
even locked, and the island shows the level. Caps Lock's light comes on
with Caps Lock, and on laptops whose mute key has a light that Genesis
knows how to set (so far HP's Victus 15, board 8A4F), it shows when the
sound is muted (the volume at 0). After two minutes without a key or a
move (and nothing playing), the screen dims to a third of its
brightness, and two minutes later on the battery (eight on the charger)
its light goes off; the first key or move brings it back. The battery
shows along the top, and the island warns at 20%, 10% and 5%. Its glance
shows how long the battery lasts and, on battery, how fast it's draining
(in watts, where the firmware says). The power button opens the
launcher with **Shut down** ready to confirm; press it again to shut down.
Locked, or at the sign-in screen, it shuts down at once, unless a program's
window is open (it may hold unsaved work): then it does nothing. The
battery, the charger, the brightness keys and the power button come through
the firmware's ACPI tables, which Genesis runs with an AML interpreter of
its own ([`aml/`](architecture.md#aml)); `battery` in the terminal shows
what it found and did.

### Sleeping when the lid closes

On laptops that sleep the modern way (suspend-to-idle, as most made since
2020 do, the HP Victus among them), Genesis can sleep when the lid closes:
turn on **Sleep when the lid closes** in Settings, Power. It's off until
it has been tried on a real laptop. Closing the lid locks the screen,
turns Wi-Fi and Bluetooth off, turns the screen's backlight off and lets
the processor idle; opening it (or pressing the power button) brings it all
back, to the lock screen, and Wi-Fi joins its network again. `standby 10` in the
terminal tries it for ten seconds without closing the lid, and `battery`
then says how it went: how long it slept, what the firmware was told, and
how much of the time the processor and the platform spent in their
deepest idle states.

### Scrolling

The mouse wheel scrolls whatever is under it, three rows a notch; two
fingers on a touchpad scroll a row at a time, and a flick carries on,
slowing, until a finger lands. Browser glides to where the wheel sends it
rather than jumping, and draws once for a burst of pointer movement rather
than once per movement. Page Up and Page Down scroll too, including back
through the terminal's last 1,000 lines, boot log included.

## Task Manager

Task Manager shows what Genesis is doing, like Windows' Task Manager, with
a glass sidebar of pages:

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

## Settings

Settings (on the shelf) changes how Genesis looks and behaves, at once and
everywhere, apps included:

- Appearance: **Dark** or **Light**; the accent colour (**Orange**,
  **Blue**, **Green**, or **Graphite** for none at all); and the
  wallpaper (**Aurora**; **Dunes**, sculpted sand dunes at twilight, or
  at dawn in light mode; **Lagoon**, clear shallow water over rippled
  sand, by moonlight or in midday sun; a topographic map of
  **Contours**; a fine grid of **Dots**; or **Plain**). The picture
  wallpapers show on their tiles as themselves.
- Account: your name and password, and **Encrypt my files** (see
  [Security](security.md#encrypted-files)).
- Sound: the volume and the startup chime.
- Pointer and clock: how fast the pointer moves, and 24- or 12-hour time.
- Power: the **Battery saver** (laptops: off, below 20%, below 50%, or
  always on battery; below 20% to start with, as Windows has it): the
  screen dims after 30 seconds idle and its backlight goes off after two,
  the processor is asked for its most saving bias and no turbo, and things
  move straight to where they go instead of animating (the island says
  when it comes on or goes off). Then how the PC sleeps, **Sleep when the
  lid closes**, and **Turn the second graphics chip off** on PCs with one Genesis doesn't use
  (NVIDIA's, on the Victus): it saves battery, and a screen on that chip's
  HDMI port stays dark, as it does in Genesis anyway. `power gpu off` tries
  it once (`power gpu on` turns it back on).
- About this PC: the processor, memory, screen, network and sound card.

Settings are saved in `/data/genesis/settings.txt` and come back at the
next start.

**Sound.** Genesis plays a short chime of two soft bell tones when it
starts. **Settings → Sound** sets the volume, turns the chime off, and
plays a test sound.

![Settings](settings.png)

![Light mode](light-mode.png)

## Apps

Browser, Notes, Photos, Calculator, Paint and Bounce are ordinary apps from
the boot drive that open windows of their own. You can also start them from
the terminal: `browser &`, `notes &` and so on (without `&`, the terminal
waits until the app ends). Browser, Notes, Photos, Bounce and Settings can
be resized, snapped and maximized, and lay themselves out again to fit.

### Browser

Browser reads web pages, with tabs, bookmarks, cookies, style sheets and
pages' scripts. It has [a page of its own](browser.md).

### Notes

A text editor. Type, select with the mouse (double-click selects a word) or
with Shift and the arrow keys, and copy, cut and paste with Ctrl+C, Ctrl+X
and Ctrl+V; Ctrl+Z undoes. Long lines wrap. Type a name and press **Save**
(or Ctrl+S) to save it to `/data`; **Open** (Ctrl+O) lists the notes there,
and `notes ideas.txt` opens one from the terminal. Closing with unsaved
changes asks whether to save them.

### Code

An editor for programs. Lines are numbered and coloured by language: Rust,
C and C++, Python, JavaScript and TypeScript, Go, Java, C#,
shell scripts, PowerShell, HTML and XML, CSS, JSON, TOML, INI, YAML and
Markdown (by the file's name). Files opens source files in it, and
`code main.rs` opens one from the terminal.

- **Enter** keeps the line's indent, and adds one after an opening
  bracket (or a colon in Python and YAML); typing a closing bracket at the
  start of a line takes one away. **Tab** and **Shift+Tab** indent and
  outdent the selected lines, with the file's own indent (tabs, or 2, 4 or
  8 spaces, worked out when it's opened).
- **Ctrl+/** comments the selected lines out, or back in. **Alt+Up** and
  **Alt+Down** move them, **Ctrl+D** duplicates the line (or selection),
  **Ctrl+Shift+K** deletes it, and **Ctrl+L** selects it. **Ctrl+C** and
  **Ctrl+X** with nothing selected take the whole line.
- **Ctrl+Z** undoes and **Ctrl+Y** (or **Ctrl+Shift+Z**) redoes, up to
  2,000 steps back. **Ctrl+F** finds (every match is marked),
  **Ctrl+H** replaces, and **Ctrl+G** goes to a line.
- Home goes to the line's first character, then its start; Ctrl+arrows
  move by words; double-click selects a word and triple-click a line.
  The bracket by the cursor and its partner are outlined.
- Saving keeps the file's line endings (CRLF stays CRLF) and a UTF-8
  byte order mark if it had one.

### Photos

Shows pictures (PNG, JPEG, GIF, BMP, WebP and SVG files), fitted to the window,
and the right way up: a phone photo taken sideways is turned as the phone
noted in it (its EXIF orientation), here and everywhere else. The
arrow keys, or **←** and **→**, go through the pictures in the folder. The
mouse wheel or **+** and **-** zoom, **0** fits the picture again and **1**
shows it at its real size. Drag a big picture to move around it.
Double-clicking a picture in Files opens it here.

### Calculator

Adds, subtracts, multiplies and divides, with the mouse or the keyboard
(digits, `+ - * / %`, Enter for the answer, Backspace, Esc to clear).
Pressing **=** again repeats the last step, and `200 + 10%` means 200 plus
10% of 200.

### Video

Plays VP9 and AV1 video with Opus sound from WebM (and IVF) files, fitted
to the window: `video clip.webm` in the terminal, or a file from the web
(`video http://host/clip.webm`): a WebM plays as it downloads, about 12
seconds ahead, and can jump anywhere in it. Space plays and pauses, **←**
and **→** jump 5 seconds, **Home** goes back to the start, and a click on
the bar under the picture jumps there; the sound card keeps time and the
picture follows it. `video --bench clip.webm` decodes as fast as it can and
says how fast. Double-clicking a `.webm` (or `.ivf`) file in Files opens it
here. YouTube itself is the goal: [Video in Genesis](video.md) says where
each stage stands.

### Music

Plays the songs in a folder, one after another: MP3 (MPEG-1 Layer III, at
32, 44.1 and 48 kHz, gapless where the file says how: LAME's header or
iTunes' note), FLAC (16 and 24 bits, any rate), WAV, and Opus in Ogg
(`.opus`, `.ogg`), each decoded by Genesis's own decoders and changed to
the sound card's 48 kHz. It opens on
`/data/Music` (or `/data`); `music song.flac` plays a song and lists its
folder, `music folder` lists another. Double-clicking a song in Files, or
dropping one on Music or its dock icon, plays it. The song's name and
artist come from its tags (ID3 in MP3s, in any script: a Hindi title shows
in Devanagari). **Space** plays and pauses, **←** and **→** jump
5 seconds, **Enter** plays the song chosen, and a click on the bar jumps
there; Back goes to the start of the song (or, near its start, the one
before). The sound is fed from a thread of its own, so drawing the window
never leaves a gap.

### PDF

Shows a PDF's pages, one under another, at the window's width:
`pdf file.pdf`, or double-click a `.pdf` in Files (or drop one on the
window or its dock icon). The mouse wheel, the arrow keys, **Page Up** and
**Page Down** (or Space), **Home** and **End** scroll; **+** and **-** (or
the toolbar) zoom from 50% to 200%, and **0** or Fit goes back to the
width. Pages are drawn by Genesis's own PDF reader (`pdf/`): paths,
colours (CMYK as Windows shows it), images (JPEG, CMYK too, and the PDF's
own), gradients, and text in the fonts the PDF embeds (TrueType,
OpenType, CFF and Type 1, as LaTeX and Acrobat use), or in Noto where it
doesn't. Encrypted PDFs that open without a password (RC4 and AES, up to
AES-256) are read too.

### Paint

Pick a colour and a brush from the toolbar and drag to paint. **C** clears,
**S** saves the picture as `painting.bmp` in `/data`, and **1** to **3**
pick a brush.

### Bounce

Balls bouncing about 50 times a second. Click or press **Space** to add a
ball, and **C** to start over. Hold an arrow key to blow the balls that
way.

## Files

- Click to select, double-click to open: a folder opens, a text file
  opens in Notes (source code in Code), a picture in Photos, a program
  (`.elf`) runs, and a zip
  archive is unpacked into a folder beside it (named after it). Paths in
  an archive that would lead outside that folder are skipped, and one that
  would unpack to more than 512 MB or 10,000 files isn't unpacked.
- The toolbar makes a **New folder** (then type its name), **Renames**,
  **Cuts**, **Copies** and **Pastes** (folders with everything in them;
  paste into another folder, or the same one for a copy; pasting what
  was cut moves it, which on the same drive is instant however big it
  is), and **Deletes** (press it twice: the first press asks).
- By keyboard: arrow keys to move, Enter to open, Backspace to go up a
  folder; **Ctrl+N** new folder, **F2** rename, **Ctrl+X** cut,
  **Ctrl+C** copy, **Ctrl+V** paste, **Delete** delete, **Esc** cancels.
- **Drag and drop.** Drag a file or folder (from Files, or an icon off the
  desktop) and let go:
  - on a folder (a row in Files, a place in its sidebar, a folder or
    drive icon on the desktop), or anywhere in a Files window to put it in
    the folder that window shows;
  - on the desktop, to put it in the Desktop folder (`/data/Desktop`);
  - on Notes, Code, Photos or Video, or their dock icons, to open it there.

  On the same drive it's moved; onto another drive (or from the Genesis
  drive, which can't change) it's copied, and holding **Ctrl** copies it
  anywhere, as "name (copy)" if the name's taken. A label by the pointer
  says what letting go will do, or why it can't; **Esc** puts it back.

![Files, with its toolbar for organizing](files-organize.png)

## The terminal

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
- `wakeups 10` counts for 10 seconds how often the cores went to sleep and
  what woke them: the less, the longer a battery lasts.
- `mem` shows memory use.
- `spin 5` keeps every core busy for 5 seconds while the shell stays
  responsive.
- `shutdown` turns the computer off; `reboot` restarts it.
- `ls`, `cd`, `cat`, `write notes.txt Hello`, `cp`, `mv`, `rename`,
  `mkdir` and `rm` work with files. `cp` copies folders too, `mv` moves
  a file or folder into another folder (or to a new name), and `rm -r`
  deletes a folder with everything in it.
- `disks` lists disks and partitions; `lspci` lists the hardware on the
  PCI bus.
- `js` runs JavaScript, on Genesis's own engine: on its own it's a console
  (type some, press Enter, see the result; `.exit` leaves), and
  `js script.js` runs a file. [Browser](browser.md#the-javascript-engine)
  says what the engine has.
- `net`, `ping`, `dns`, `fetch` and `wifi` use the network: see
  [Networking](networking.md). `bluetooth` says what Bluetooth is
  doing, `bluetooth start` and `off` turn it on and off, `bluetooth
  find` lists the devices around, and `bluetooth pair NAME` pairs with one
  ([Bluetooth](networking.md#bluetooth)).
- `firewall` shows what's open and what's been turned away: see
  [Security](security.md#the-firewall).
- `gpu` says what Intel graphics the PC has, reading the chip's registers
  (its fuses, clocks, power saving, what the display shows, and how deep it
  lets the memory sleep meanwhile); `gpu
  blit` gives its blitter a first job, filling a test picture, and `gpu
  render` gives both its engines a few small jobs and one that never
  ends, to see that they come back from it. `gpu flip` shows a second
  or two of pictures by it, and `gpu screen on` has it show the desktop, for 15
  seconds unless `gpu screen keep` is typed; `gpu screen off` ends that,
  and `gpu screen` says how it goes. `gpu sleep on` has the chip sleep
  between jobs, which saves power, till `gpu sleep off` or a restart, and
  `gpu sleep` says how much of the last second it slept (see [Trying the
  graphics chip's sleep](real-hardware.md#trying-the-graphics-chips-sleep)).
  Nothing uses the GPU otherwise: see
  [Graphics](architecture.md#graphics-the-gpu), and [how to try
  these](real-hardware.md#trying-the-graphics-commands) on a real PC.
  `gpu node on` shows Linux programs a *simulated* GPU, to see what their
  3D driver would ask of a real one (`gpu calls`): it draws nothing, so 3D
  programs show empty pictures until `gpu node off`.
- `battery` shows the battery and charger, and what the firmware's AML
  did: whether ACPI mode was on, the embedded controller, each event
  (`_Q11`, say) and what it told which device.
- `power` shows where the power goes: the battery's drain in watts and
  how long that leaves, the processor's watts (package, cores, graphics,
  and the whole platform) and how much of the time its package and a core
  spent idle in each state, over two seconds (`power 60`: a minute), how
  much of it Intel's graphics slept, and each device's power state and link
  power saving. The hardware report has the same, but for the graphics,
  since it was last written.
- `report` saves the hardware report (also saved by itself at every start)
  to `/data/genesis/hardware-report.txt`: the boot log, every device, the
  disks, the network and the touchpad search, for reading on another PC.
  Each line of the boot log there (and on the serial port) says when it
  happened, in seconds since the kernel started, to show what makes
  starting slow.
- `cp /boot/genesis/programs/counter.elf counter.elf`, then
  `run counter.elf`, installs an app on the data disk and runs it from
  there.
- `a | b` sends what `a` prints to `b`; `> file` saves the output to a
  file, and `>> file` adds it to the end. `grep` (lines with some words;
  `-i` ignores case), `head` and `tail` (the first or last 10 lines, or as
  many as you say), `sort` (`-r` backwards) and `wc` (lines, words and
  bytes) read what's piped in, or a file:
  - `help | grep wifi`
  - `ls /boot/genesis/programs | sort -r | head 3`
  - `grep -i todo notes.txt`, `wc notes.txt`
  - `help > help.txt`, then `uptime >> help.txt`

  A program reads a pipe as its input, and its output goes down the pipe
  or to the file: `cat notes.txt | run wc`, `tree /boot | head 4`. What
  goes along a pipe is bytes, so a program's binary output survives
  (`/data/busybox gzip -c paper.pdf > paper.gz`).
- Type an app's name to run it, with arguments after it:
  - `journal Bought milk` adds an entry to `journal.txt`, which stays on
    disk between restarts.
  - `tree` draws the current folder (or `tree /boot`) as a tree.

### Linux programs

Genesis runs Linux programs too: ones built as a single file (statically
linked), which is how many small Linux tools come, and a Linux system's
own, which use shared libraries (see below). Put the file on the data
drive and run it by its path, with arguments after it, as any program;
quotes keep words together (`"two words"`). BusyBox, the set of Unix
commands in one program, is a good first one (its static build for x86-64
is on busybox.net):

- `/data/busybox ls -l /data`, `/data/busybox sha256sum photo.jpg`
- `/data/busybox awk "{ s += $1 } END { print s }" numbers.txt`
- `/data/busybox seq 1 20 > n.txt`, then `/data/busybox sort -rn n.txt |
  /data/busybox head -n 3`
- `/data/busybox gzip -c paper.pdf > paper.gz`, `/data/busybox tar cf
  files.tar a.txt b.txt`
- `/data/busybox sh -c "for i in 1 2 3; do echo $i; done"` runs a little
  shell script

A Linux program sees Linux: `uname` says Linux, files and folders are
where Genesis has them (`/data`, `/boot`), your files belong to it, and
`free`, `uptime` and `ps` work. When one asks for something Genesis
doesn't do yet (a network socket, say), the terminal says so once and the
program carries on as it would on a Linux without it. See
[Known limits](limits.md#linux-programs) for what doesn't work yet.

**A Linux system's programs.** Most Linux programs use shared libraries,
which they find in the folders of the Linux system they're from (`/lib`,
`/usr/lib`). A Linux program sees Genesis's drives where they are
(`/data`, `/boot`), and every other folder at the top (`/bin`, `/lib`,
`/usr`, `/etc`, `/tmp` ...) is in `/data/linux`: unpack a Linux system's
files there, and its programs run. Alpine Linux's "mini root filesystem"
(a 4 MB download from alpinelinux.org) is a small one to start with:

- `mkdir /data/linux`
- `/data/busybox tar xzf /data/alpine-minirootfs-3.25.1-x86_64.tar.gz -C /`

Then its programs run by name (the shell looks in `/data/linux`'s
`/usr/bin`, `/bin` and the rest for a program it doesn't know) or by their
Linux path: `apk info` lists Alpine's packages, `/bin/ls -l /etc`,
`getconf PAGESIZE`. Its BusyBox commands (`/bin/ls`, `/bin/tar`) are
links to `/bin/busybox`; FAT has no links, so Genesis keeps each as a
small file marked as one, and follows it. Programs from other systems can
share the folder: Debian's, which use glibc, find their libraries in
`/usr/lib/x86_64-linux-gnu`, given the link `/lib64` to `usr/lib64` that
Debian has (`/bin/ln -s usr/lib64 /lib64`).

**A Linux shell.** A Linux program run in the terminal has the terminal
while it runs, as on Linux: it can start other programs, pipe between
them, take each key as it's pressed, and draw anywhere on the screen.
`sh` runs Alpine's shell (BusyBox's `ash`), and from there it's Linux:

- its line editing (the arrow keys, Home and End, Tab to complete, the
  commands typed before);
- pipes and scripts: `ls /bin | wc -l`, `for i in 1 2 3; do echo $i;
  done`, a file starting `#!/bin/sh` run by its name;
- jobs in the background: `sleep 9 &`, `jobs`, `wait`;
- `tar xzf archive.tar.gz` and `tar czf` (they zip and unzip through a
  pipe to another process), `ps`, `free`; programs that use several
  threads, such as `xz -T0` (one per core);
- programs that talk through sockets: `syslogd &` keeps a log (in
  `/var/log/messages`), and `logger hello` writes to it through
  `/dev/log`, a socket's file (`ls -l` shows it with an `s`);
- programs with windows, made for Wayland: their windows open on the
  desktop (Genesis tells them where with `WAYLAND_DISPLAY`), and are typed
  in, clicked, scrolled, resized and closed as Genesis's own are.
  `waylandtest 30` shows one for 30 seconds; `apk add foot`, then `foot`,
  opens a terminal of its own with a shell in it (it needs a font in
  `/usr/share/fonts`: `apk add font-dejavu`, say). Text they copy goes on
  Genesis's clipboard, and what's there they paste (in `foot`,
  Ctrl+Shift+C and Ctrl+Shift+V). GTK 3 programs run too: `apk add
  galculator`, then `galculator`, is a scientific calculator, its menus,
  dialogs and pictures and all;
- programs that play sound, through ALSA (Linux's sound devices,
  `/dev/snd`): `apk add alsa-utils`, then `speaker-test -t sine -l 1`
  says "front left", "front right" in tones, and `aplay song.wav` plays
  a WAV file. Several play at once, mixed with Genesis's own sound, at
  Genesis's volume. They can't record yet;
- Windows programs, through Wine: `apk add wine` (about 240 MB to
  download), then `wine notepad` opens Windows' Notepad in a window, and
  `wine cmd` gives Windows' command line in the terminal. The first time,
  Wine makes its Windows folder, `/data/.wine` (its C: drive is
  `drive_c`), which takes a few minutes, and offers to download Wine Mono
  for .NET programs (see below; Cancel is fine if you have none, and with
  `export WINEDLLOVERRIDES="mscoree,mshtml="` first it doesn't ask, but
  then no .NET program runs). Their
  windows have Windows' own title bar, and no title bar of Genesis's:
  drag it to move the window, and use its buttons. Their sound plays,
  through Wine's ALSA driver. Real programs run too, 64-bit and 32-bit
  ones; Wine's own 32-bit ones are in `C:\windows\syswow64` (`wine
  'C:\windows\syswow64\notepad.exe'`). A Wine folder made before
  32-bit programs ran has its 32-bit half made once with
  `WINEBOOTSTRAPMODE=1 wine wineboot -u` (a few minutes):
  - 7-Zip: its installer, `wine 7z2606-x64.exe /S`, puts it in
    `C:\Program Files\7-Zip` without asking anything; then `wine
    "/data/.wine/drive_c/Program Files/7-Zip/7z.exe" a files.7z folder`
    packs a folder (in a few seconds, on several threads), and `l`, `t` and
    `x` list, test and unpack an archive (`a -tzip` makes a zip), and
    `7zFM.exe` is its window, a file manager of archives and folders;
  - Notepad++ (its portable package, unpacked by 7-Zip: `7z.exe x
    npp.8.9.9.1.portable.x64.7z -onpp`): `wine npp/notepad++.exe file.txt`
    opens a file to change, with its menus, toolbar and tabs, and Ctrl+S
    (or File, Save) saves it;
  - Notepad++'s own installer (`npp.8.9.9.1.Installer.exe`, a 32-bit
    one made with NSIS, as most Windows installers are): `wine
    npp.8.9.9.1.Installer.exe` asks for a language, steps through its
    pages, puts the 32-bit Notepad++ in `C:\Program Files
    (x86)\Notepad++`, and starts it;
  - PuTTY (`putty.exe`, one file): `wine putty.exe -raw host -P port`
    connects in a window of its own (closed when the other end closes
    it), and `-sessionlog file` keeps what came back; for now what's
    typed goes out as two bytes a letter, so it isn't much use for
    logging in to anything yet (SSH hasn't been tried);
  - programs written for .NET Framework (4.8 and before), with Wine Mono:
    fetch `wine-mono-11.3.0-x86.msi` (83 MB, from dl.winehq.org), then
    `wine msiexec /i wine-mono-11.3.0-x86.msi /qn` (Wine's own offer to
    download it does the same, but hasn't been tried); it takes about three
    minutes and 320 MB (its installer kept among them). Then `wine
    program.exe`, in the terminal or with windows (Windows Forms).
    64-bit ones and those made for any processor run; ones made only for
    32-bit haven't been tried;
  - programs for the newer .NET (5 and later) that bring their own runtime
    ("self-contained"), which don't need Wine Mono: `wine program.exe`
    in their folder, windows too, but some that calculate hard on several
    threads stop for good (see [the limits](limits.md));
  - big ones, such as Chrome, not yet in a way to use every day: Chrome's
    window opens and shows pages, but slowly, and only with its protections
    off (see [Limits](limits.md));
- programs that draw 3D: OpenGL (through EGL, in a Wayland window), and
  in Windows programs OpenGL and Direct3D 9, all drawn by the processor
  with Mesa (`apk add mesa-egl mesa-gl`; Wine brings them). Small 3D
  runs (in QEMU a grid of 400 cubes draws 68 to 177 times a second);
  games of today need the GPU, which isn't used for 3D yet (see [Known
  limits](limits.md#linux-programs));
- full-screen programs: `vi file.txt` (`i` to type, Esc, then `:wq` to save
  and leave), `less file.txt` (Space for the next page, `q` to leave),
  `top` (`q` to leave).

Ctrl+C interrupts the program that has the terminal (at the shell's
prompt, it clears the line). `exit` goes back to Genesis's shell.

**The network.** Linux programs reach the network as Genesis's own apps
do: `apk update`, then `apk add nano`, installs Alpine's packages (from
its servers, checked with their keys), `wget` downloads, `nslookup` looks
up a name, `df -h` tells the drives' free space. They ask for names themselves, of the name server the network
gave Genesis (which Genesis writes in `/etc/resolv.conf` for them).
Programs on this computer can talk to each other over 127.0.0.1; one that
waits for connections (a server) is reached only from this computer,
unless you open its port to others: `firewall open 8080`, until Genesis
restarts or `firewall close 8080`.

`frames` and `gfxbench` measure the desktop's drawing: see
[Smooth drawing](architecture.md#smooth-drawing). `diskbench /data 32` times
writing and reading a drive: see [Testing](testing.md#measuring-the-drives-speed).

![Apps using files](file-apps.png)

![Files on the data disk](files.png)
