# How Genesis is built

The parts of Genesis, what's inside the kernel, how it boots, how memory is
laid out, and how the desktop draws smoothly. [Writing an
app](writing-apps.md) covers the `genesis` library apps are built on, and
[Testing](testing.md) how each part is checked.

- [The parts](#the-parts)
- [More about some parts](#more-about-some-parts)
- [Inside the kernel](#inside-the-kernel)
- [How it boots](#how-it-boots)
- [Memory layout](#memory-layout)
- [System calls](#system-calls)
- [Smooth drawing](#smooth-drawing)
- [Graphics: the GPU](#graphics-the-gpu), and [3D for programs](#3d-drawn-by-the-processor)

## The parts

What each folder holds. Most of them are also tested on the build machine
(see [Testing](testing.md#tests-on-the-build-machine)).

| Folder | What it is | More |
|---|---|---|
| `boot/` | The bootloader: a UEFI app that loads the kernel and apps (checking them against their signed list, `verify.rs`), then hands over the machine | [How it boots](#how-it-boots) |
| `kernel/` | The kernel | [Inside the kernel](#inside-the-kernel) |
| `common/` | Code the bootloader and kernel share: boot info, ELF reader, page tables, address layout | |
| `user/` | `genesis`, the library every app uses: system calls, `println!`, files, memory, the clipboard, windows, the app toolkit, threads (`thread`), locks (`sync`: futexes, `Mutex`, `Condvar`), what the processor can do (`cpu`), entry point | [Writing an app](writing-apps.md) |
| `programs/` | Apps. Every folder here is built and put on the boot drive | [Apps](using-genesis.md#apps) |
| `fonts/` | Google's Noto fonts, and Noto Sans turned into glyph bitmaps for the desktop and apps | [Text and fonts](text-and-fonts.md#the-fonts) |
| `text/` | Text in any size and the world's scripts, all our own | [Text and fonts](text-and-fonts.md#the-text-engine) |
| `gfx/` | The desktop's pixel maths on whole rows, in plain Rust and in SSE2 assembly | [Below](#gfx) |
| `image/` | Reading pictures, all our own, and writing PNGs | [Below](#image) |
| `svg/` | SVG pictures drawn at any size, all our own | [Below](#svg) |
| `video/` | Video, all our own: a VP9 decoder and the WebM and IVF containers | [Below](#video) |
| `av1/` | An AV1 decoder, all our own | [Below](#av1) |
| `audio/` | Sound formats, our own: an Opus decoder | [Below](#audio) |
| `media/` | Video and sound in web pages, without the hardware | [Below](#media) |
| `web/` | The Browser's hardware-free half | [Browser](browser.md#how-its-built) |
| `http/` | HTTP/1.1 for streaming downloads, hardware-free | [Browser](browser.md#how-its-built) |
| `js/` | Genesis's JavaScript engine | [Browser](browser.md#how-its-built) |
| `tls/` | TLS 1.3 and 1.2 and their cryptography, all our own | [Networking](networking.md#https) |
| `wifi/` | Wi-Fi's hardware-free half | [Networking](networking.md#how-its-built) |
| `bluetooth/` | Bluetooth's hardware-free half: HCI, starting Intel's controllers, finding, connecting to and pairing with devices, keyboards and mice, and a simulated controller to test it on | [Networking](networking.md#bluetooth) |
| `power/` | Power management's hardware-free half: an NVMe drive's low-power state table (APST), as Linux builds it | [Below](#inside-the-kernel) (`nvme.rs`, `energy.rs`) |
| `firmware/` | Intel's Wi-Fi firmware for the AX211 (not in the repository: [`firmware/README.md`](../firmware/README.md) says where to get it) | [Networking](networking.md#how-its-built) |
| `gpu/` | The GPU driver's hardware-free half: Intel's Gen12 graphics (registers, forcewake, the GGTT, context images, commands, running work on its engines, page flips, interrupts, the driver's steps, and what the render node answers), tested against a simulated GPU | [Graphics](#graphics-the-gpu) |
| `hid/` | The touchpad driver's hardware-free half: HID report descriptors, touch gestures, and finding touchpads in the ACPI tables | |
| `aml/` | An interpreter for AML, the bytecode in a PC's ACPI tables | [Below](#aml) |
| `calc/` | Arithmetic for Search's answers: numbers, `+ - * / % ^`, brackets | |
| `tools/secureboot/` | `genesis-sign`, Genesis's own signing tool (for the build machine): Authenticode signatures for EFI programs, and the signed list of the kernel's and programs' hashes; `make-key.ps1` makes the key. `secureboot/` holds the key's certificate | [Secure Boot](secure-boot.md) |

## More about some parts

### `gfx/`

The desktop's pixel maths on whole rows (mixing, tinting, stretching,
shrinking, blurring), in plain Rust and in SSE2 assembly that zeroes the
vector registers when done. [Smooth drawing](#smooth-drawing) says what it
buys.

### `image/`

Reading pictures, all our own: PNG (with DEFLATE), JPEG (baseline and
progressive), GIF, BMP and WebP (lossy, lossless, with alpha, and animated,
composited as libwebp does), and SVG through `svg/`; and writing PNGs
(DEFLATE with LZ77 and the fixed codes), for screenshots.

### `svg/`

SVG pictures drawn at any size, all our own: a forgiving XML reader, CSS
(`<style>` rules, the `style` attribute, inheritance, `var()`), paths
(every command, arcs included), the shapes, `use` and `symbol`, `viewBox`,
transforms, strokes (joins, caps, dashes), gradients, patterns, clip paths
and masks, filters (blurs, drop shadows, colour matrices, blending) and
embedded pictures, with an anti-aliased rasterizer.

### `video/`

Video, all our own: a VP9 decoder (profile 0, 8-bit 4:2:0: every block
size, intra and inter prediction, the transforms, the loop filter, tiles,
scaled references) and the WebM and IVF containers. Its constant tables are
generated from libvpx's source (`video/tools`). [Video in
Genesis](video.md) has the whole story.

### `av1/`

An AV1 decoder, all our own and following the specification's decoding
process: the three profiles, 8, 10 and 12-bit, every chroma format, every
coding tool, the filters (deblocking, CDEF, loop restoration,
super-resolution, film grain), tiles on threads, and Annex B. Its tables are
generated from the specification's source (`av1/tools/gen_tables.py`).
Exact, but not fast yet (see [Video in Genesis](video.md#stage-5-av1-and-4k)).

### `audio/`

Sound formats, our own: an Opus decoder (RFC 6716 with RFC 8251's updates:
SILK, CELT and hybrid, stereo, multistream), in fixed point.

### `media/`

Video and sound in web pages, without the hardware (Browser plays through
it; see [Video in web pages](media.md)): the HTML media element's model
(`<video>`, `<audio>`: ready and network states, playing, pausing, seeking,
`buffered`, `seekable` and `played`, and their events in the HTML spec's
order), Media Source Extensions (`MediaSource` and `SourceBuffer`: the coded
frame processing algorithm, removal, eviction, `timestampOffset`, append
windows, segments and sequence modes, `changeType`) and the byte streams
they read: WebM, and fragmented MP4 with `vp09`, `av01` and `Opus` tracks.

### `aml/`

An interpreter for AML, the bytecode in a PC's ACPI tables: loads the DSDT
and SSDTs into a namespace (devices, methods, names, operation regions and
their fields) and runs methods, reaching the hardware through a handler
(memory, I/O ports, PCI configuration space, the embedded controller). Also
what a battery's `_BIX`, `_BIF` and `_BST` mean (`battery`), how to
tell the firmware about sleeping through its low-power S0 idle device's
`_DSM` (`lps0`), and where its LPIT says the low-power idle states' time
is counted (`lpit`). Code outside
methods that fails while loading is skipped term by term, and it measures
its own stack (about 700 bytes a level of nesting). On the Victus's 480 KB
DSDT: 6,612 objects in 15 ms, nothing skipped ([Testing](testing.md#trying-real-tables-servers-and-streams)
says how to run a PC's own tables).

## Inside the kernel

Inside `kernel/src/`:

| File | What it does |
|---|---|
| `main.rs` | Startup sequence |
| `console.rs` | Screen driver: pixels, text, scrolling, crash output |
| `console/grid.rs` | The terminal's screen while a Linux program has it: a grid of characters and colours, changed by the codes terminals understand (VT100 and xterm's) |
| `serial.rs` | Serial port, for debug output to the host PC |
| `cpu.rs` | Wrappers for low-level CPU instructions, and reading a model-specific register that may not be there (`try_read_msr`: the fault is taken and passed over, as Linux's `rdmsr_safe`) |
| `gdt.rs` | Each core's segment table and task state: kernel segments, user ones where Linux has them (32-bit code, data, 64-bit code), the running thread's own (thread-local) ones, emergency stack |
| `smp.rs` | Multi-core: each core's own state, starting the other cores, and running a function on every core (`on_every_core`, for what each keeps for itself, such as its model-specific registers) |
| `interrupts.rs` | Interrupt table, crash screen, stopping crashed apps |
| `acpi.rs` | Reads the firmware's ACPI tables to find CPU cores and interrupt controllers, how to turn the PC off, and where its events are (the AML in them runs in `laptop.rs`) |
| `apic.rs` | The APIC interrupt controllers and their timer |
| `keyboard.rs` | PS/2 keyboard driver, and the controller it shares with the mouse; which keys are down, and each key going down, repeating and coming up |
| `mouse.rs` | PS/2 mouse driver |
| `i2c.rs` | I2C through the DesignWare controllers in Intel chipsets (waking them, and giving them a register address if the firmware left them without) |
| `touchpad.rs` | Touchpads on I2C (HID over I2C): finding one (three tries, a stuck bus started again at standard speed), switching it to report fingers, and reading it |
| `wifi/` | Wi-Fi cards: which one, which firmware it runs, and whether that's on the boot drive (reading its registers only). Turned on, a thread of its own runs the card: `card.rs` starts an AX211 with its firmware and radio settings, sends its firmware commands (reading its error log if it stops) and send queues, has it interrupt by MSI (on trial until 20 lots of frames have each come with one), sets it up as a station (keeping the country's rules the firmware gives) and scans the channels they allow; `card/join.rs` joins a network (the channel and its width, the router as a station, authentication, association, WPA2's keys), moves frames between the card and the network stack, leaves when the router announces a channel switch, and leaves; `mod.rs` picks a network's router (5 GHz when it's heard well) and steps down when one refuses. Starting, scanning and joining on 2.4 GHz work on the Victus; 5 GHz and wider channels are waiting to be tried there; `memtest` checks its memory layout |
| `laptop.rs` | A laptop's own hardware, through its firmware's AML: loads the tables, turns ACPI mode on, tells the firmware the embedded controller is ready (`_REG`) and runs its start-up as Windows would; then, every 50 ms, runs the `_Qxx` method the embedded controller asks for and acts on what it tells devices (brightness keys, the battery, the charger, the lid), watches the power button, and reads the battery every 15 s; it finds the lid and the low-power S0 idle device, and does the sleeping; and it turns the discrete graphics chip off and on (D3hot, then the root port's `_PS3` and the power resources its `_PR3` lists) |
| `energy.rs` | Where the power goes, for `power` and the hardware report: the battery's drain in watts and the time it leaves, the processor's energy counters (RAPL: package, cores, graphics, platform) and the time its package (PC2 to PC10) and each core (C1, C6, C7, read on that core) spent idle, as Linux's `turbostat` reads them on Alder Lake, and each device's power state and PCI Express link power saving (ASPM, which it leaves as the firmware set it where the FADT says so, as on the Victus); and what the processor is asked for: on the charger the firmware's own settings, on battery a bias towards saving power (EPB 8), with the battery saver the most saving one and no turbo (EPB 15, the target ratio its base one), applied on every core at once (`smp::on_every_core`) and every value put back as it was (Speed Shift stays off: once on, it can't be turned off until a restart) |
| `sleep.rs` | Sleeping (suspend-to-idle): what the desktop, the touchpad and `standby` need to know (asleep, asked to sleep, asked to lock), and the LPIT's counters of time spent in the low-power idle states |
| `ec.rs` | The embedded controller: reading and writing its 256 bytes, and asking what happened, through its two I/O ports |
| `keychain.rs` | Secrets kept for you (Wi-Fi passwords, paired Bluetooth devices), sealed on the drive with ChaCha20-Poly1305 under a key from your password's PBKDF2, opened at sign-in, sealed again when the password changes |
| `time.rs` | The time since Genesis started, in nanoseconds, by the processor's cycle counter: how fast that counts, cores whose counters differ, going on after sleep |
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
| `gui/wayland/` | The desktop's Wayland server, for Linux programs' windows: its thread and the objects each program has (`mod.rs`), the messages (`wire.rs`), a window on the desktop (`window.rs`), the keymap programs are given (`keymap.rs`) |
| `pci.rs` | Finds devices on the PCI bus |
| `ahci.rs` | SATA disk driver (AHCI): reads and writes sectors by DMA |
| `nvme.rs` | NVMe SSD driver: admin and I/O queues, reading and writing up to 256 KiB a command (through a list of pages; less if the drive says), one at a time; a drive that can enter its low-power states by itself is told when (APST, Linux's table, not saved by the drive) |
| `usb.rs` | USB through xHCI: finding devices (and noticing them come and go), boot-protocol keyboards and mice, USB sticks and drives (SCSI over bulk-only transport, up to 256 KiB a command), hubs (up to five deep), phones sharing their connection (RNDIS and CDC Ethernet), and Bluetooth controllers (their commands, events and data, for `bluetooth.rs`) |
| `bluetooth.rs` | Bluetooth: asks Intel's controller what it is, sends it its firmware, starts it and gives it its configuration; then runs the `bluetooth` crate's host on it, on a thread of its own, passes on what's typed and moved, and keeps a picture of it all for the panel (`gui/desktop/bluetooth.rs`) |
| `block.rs` | Block devices: disks and slices of them (partitions) |
| `storage.rs` | The disks found, and their partitions (MBR and GPT) |
| `fat.rs` | The FAT16/FAT32 filesystem: read, write, folders, long names, formatting. Runs of neighbouring clusters are read and written in one go, and the FAT is written a sector at a time (each sector once per change), before what depends on it. The 64 folders used last are kept as they are on the disk (up to 4 MiB), so a path's folders aren't read again for each file, and looked in where they're kept, by a number made of each name once a few have been looked for. The first 64 bytes of the last 4,096 files asked for are kept too, until the file is changed or its clusters are freed: that's where a sealed file says how big it is, and all that a symbolic link holds. `fat/stream.rs` reads a file a piece at a time (finding its clusters as reading reaches them) and writes one into new clusters that become its contents when it's finished (or saved), so the old contents stay until then; `fat/change.rs` changes pieces of a file where they are, all of them or none. Renaming onto a file that's there switches that file's entry over in one sector's write, so there's a whole file at the name, the old one or the new, whatever fails halfway. Since part 95 a name is looked up where it is in its folder (its long name's UTF-16, or its 8.3 entry), and only the entry found is made: making every entry of the folder, names and all, for each lookup came to half a billion heap allocations, under the volume's lock, while Wine made a new prefix. Looking for free room, it passes by the FAT's sectors it has seen to have none (a bit each, until a cluster in one is freed): reading through them all, a sector at a time, came to a thousand reads for every other save of a small file on a drive with a big program on it |
| `fs.rs` | Mount points: `/boot` (read-only), `/data` (volumes labelled GENESIS), `/disk1`... (anything else, read-only); files read and written a piece at a time (opened or sealed as they go); which files are open or being changed, so none is deleted, replaced or moved under a program reading or writing it (Linux programs may, folders too: the file's users follow it); and what's kept beside a file for it (`Kept`: its attributes) |
| `accounts.rs` | The user's account: name, and a check value made from the password's salted PBKDF2 |
| `vault.rs` | Encrypted files: the file key (sealed with a key from the password, opened at sign-in), sealing files in pieces of 64 KiB as they're written and opening them a piece at a time as they're read (each piece's nonce says its number and whether it's the last), and sealing the files already there |
| `crypto.rs` | SHA-256, HMAC and PBKDF2 (from `tls/`, with the processor's SHA instructions if it has them), checked against test vectors at boot |
| `random.rs` | Random numbers (RDRAND where there is one, mixed with the clock) |
| `hda.rs` | HD Audio driver: codec commands, finding the output path (to speakers and headphones before HDMI), the playback stream; Intel's own controller first, its "Smart Sound" DSP included; the codec into D3 while nothing plays and back (`codec_to_d3`, `codec_to_d0`, for the mixer) |
| `audio.rs` | The mixer: programs' sound queues, volume, the startup chime |
| `e1000.rs` | Intel e1000 network card driver |
| `rtl8168.rs` | Realtek RTL8111/8168 network card driver (the wired network in many laptops) |
| `report.rs` | The hardware report saved to the GENESIS drive |
| `gpu.rs`, `gpu/screen.rs` | Intel's own graphics: finding the chip, mapping its registers and GGTT, memory it reaches, its interrupts, and the `gpu` command; the desktop's frames shown by it (see [Graphics](#graphics-the-gpu)) |
| `net/` | TCP/IP: Ethernet, ARP, IPv4, ICMP, UDP (`mod.rs`, which also switches between a cable and a phone, and sends packets for this computer itself round again: the loopback), DHCP, DNS (answers kept for their lifetime, up to 5 minutes) and TCP with HTTP (GET and POST, and unpacking gzip), and waiting for connections for Linux programs' servers (`tcp.rs`); apps' streaming downloads and the connections kept open for them, up to 6 per server (`stream.rs`), which can also switch to a WebSocket and then carry bytes both ways |
| `gui/lock.rs` | The lock screen (checking the password on a thread of its own), and making the account the first time |
| `files.rs` | Each app's open files: keyboard, screen and files on disk, each with a lock of its own so a slow disk doesn't hold up the app's other files |
| `memory.rs` | Physical memory manager, kernel page tables, kernel stacks. The lowest free frame is given out first, so memory just freed is used again before memory never used; each core keeps up to 64 free frames, so a page that's touched takes no lock another core wants, and up to 8 stacks of ended threads are kept a few seconds for the next ones. Since part 96, each frame's share count (a Linux program's pages shared with its copy after `fork`, the page cache's with every program mapping them) is an atomic in an array beside the frame bitmap, 2 bytes a frame, not a tree from the kernel heap behind one lock: once the cache kept frames shared, that lock was taken for every page freed, and the heap's every allocation took three times as long while Wine made a prefix |
| `heap.rs` | Kernel heap, so kernel code can use `Box`, `Vec` and `String`. Each core keeps up to 128 KiB of the blocks up to 16 KiB freed on it, a list for each size, so most allocations take no lock that another core wants. Big allocations (128 KiB and up: whole-screen pictures, photos, window snapshots) get pages of their own, which go straight back when freed; every few seconds what the cores keep goes back and long free stretches give their pages back too, so the heap doesn't stay grown |
| `bell.rs` | How threads that serve others wait for work: whoever has some rings |
| `scheduler.rs` | Threads (up to 1024, those ready or due found from bit sets rather than by looking at every thread) and preemptive multitasking; apps' own threads (joining, futexes); since part 93 a "thread cleanup" thread frees threads that ended unwaited-for (a core's idle thread, which did, runs only when nothing else is ready: switched away while it held a lock, such as the kernel heap's, it left every core waiting for it, and Genesis frozen) |
| `sync.rs` | The kernel's locks (`Mutex`): who waits for one lets other threads run (see [Waiting for a lock](#waiting-for-a-lock)) |
| `vectors.rs` | Each app thread's vector registers (x87, SSE, AVX), saved and loaded on every switch with XSAVE (or FXSAVE) |
| `process.rs` | Apps: address spaces, the program loader, entering user mode, apps' blocks of memory of their own (given back to the computer when freed, forgotten only by the cores running the app), and how much memory an app may have |
| `process/merge.rs` | Linux programs' equal pages, found by a thread of the kernel's and kept once (see [Linux programs](#linux-programs)) |
| `syscall.rs` | System calls, the only way apps can reach the kernel (a Linux program's go to `linux.rs`) |
| `usercopy.rs` | The kernel's only way into an app's memory: copies to it and from it, and one atomic change (for `futex`), whose page faults fail the call instead of stopping Genesis (see [An app's memory in a system call](#an-apps-memory-in-a-system-call)) |
| `linux.rs` | Linux programs: starting one as Linux does (its arguments, environment and auxiliary vector on its stack) and answering Linux's system calls with Genesis's files, memory, time and futexes (see [Linux programs](#linux-programs)) |
| `linux/memory.rs` | A Linux program's memory: its areas (`mmap`, `munmap`, `mprotect`, `mremap`, `brk`), each page given when it's first touched (`mincore` says which have been) |
| `linux/memfd.rs` | Memory shared by its descriptor (`memfd_create`) or by a name in `/dev/shm` (`shm_open`): pages, made as they're touched, that every program mapping them (MAP_SHARED), and the desktop, see the same |
| `linux/inotify.rs` | Hearing what's done to files (inotify): Linux's calls and records for what `fs/watch.rs` tells |
| `linux/oom.rs` | Memory running out: which Linux program is ended to make room, and saying so |
| `linux/events.rs` | Waiting Linux's newer ways: on many files at once (epoll), and on a counter (eventfd) or a timer (timerfd) |
| `linux/pty.rs` | Pseudo-terminals (`/dev/ptmx`, `/dev/pts/N`): a terminal app's shell's terminal, with Linux's line editing |
| `linux/paths.rs` | Where a Linux program's files are: Genesis's drives, and every other top folder in `/data/linux`; symbolic links followed |
| `linux/processes.rs` | Linux processes: their numbers, parents, groups and sessions, how each ended (for `wait4`), and the signals sent to each, in a table that a signal can be sent from anywhere into (Ctrl+C from the keyboard's interrupt) |
| `linux/signals.rs` | What a Linux program does with each signal, which it blocks, and running its handler (a frame on its stack, which `rt_sigreturn` puts back) |
| `linux/locks.rs` | Locks on files between Linux programs: a process's (`fcntl`), an opening's (F_OFD_SETLK), and `flock`'s |
| `linux/peer.rs` | One Linux program reading and writing another's memory (`process_vm_readv`, `process_vm_writev`) |
| `linux/pipes.rs` | Pipes between Linux programs, and waiting for any of several files (`poll`, `select`) |
| `linux/sockets.rs` | Network sockets for Linux programs over Genesis's own stack: TCP (made, or waited for: a server), UDP; `/etc/resolv.conf` as the network says |
| `linux/unix.rs` | Sockets between Linux programs (AF_UNIX): named by files or abstract names, or made in pairs; streams, datagrams and packets, passing open files |
| `linux/terminal.rs` | The terminal as Linux programs see it: lines or single keys, shown or not, the keys' codes, Ctrl+C as a signal, its process group |
| `linux/procfs.rs` | `/proc`, made up as it's read: a folder for each process, how busy the processors are; and of `/sys`, which processors there are |
| `linux/tls.rs` | A Linux program's thread-local segments (`set_thread_area`, `get_thread_area`), which Wine's 32-bit side finds each thread's TEB through: only data segments, as Linux allows |
| `linux/xattr.rs` | Extended attributes, kept in a file beside each file that has them |
| `linux/threads.rs` | A Linux program's threads: each one's number, the signals it blocks and those sent to it alone, the word cleared when it ends, and the locks it leaves behind (`set_robust_list`) |
| `linux/sound.rs` | Sound for Linux programs: ALSA's devices (`/dev/snd/controlC0`, `/dev/snd/pcmC0D0p`), its rules for a stream's parameters, and each stream played as a queue in Genesis's mixer |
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

The bootloader also checks the kernel and every program against their
signed list of hashes (with Secure Boot on, a changed kernel doesn't
start): see [Security](security.md#secure-boot).

## Memory layout

| Virtual address | Contents |
|---|---|
| `0x0000_0000_0040_0000` | the running app's code and data (each app has its own) |
| `0x0000_1000_0000_0000` | the app's heap of small blocks, growing upward as it asks for memory (up to 1 GiB) |
| `0x0000_2000_0000_0000` | the app's big blocks (256 KiB and up), each with pages of its own and an unmapped page after it, given back when freed |
| `0x0000_5000_0000_0000` | the app's windows' pixels, which the desktop reads too (32 MiB per window) |
| `0x0000_6000_0000_0000` | the stacks of the threads the app starts (16 MiB apart) |
| `0x0000_7FFF_FFFF_0000` | top of the running app's stack |
| `0xFFFF_8000_0000_0000` | all physical memory (the "direct map") |
| `0xFFFF_C000_0000_0000` | the kernel heap |
| `0xFFFF_E000_0000_0000` | kernel stacks, each above an unmapped guard page |
| `0xFFFF_FFFF_8000_0000` | the kernel itself |

The kernel half is the same in every address space, but apps can't touch it.
Anything not listed, including address 0, is unmapped, so a bad pointer
faults instead of quietly corrupting memory.

### Memory that goes back

Since part 69, memory an app is done with goes back to the computer
while the app runs, and files don't sit in memory while they're open:

- **Big blocks of their own.** The `genesis` heap asks the kernel for a
  block of its own (MEMORY_MAP) for anything of 256 KiB and up: just the
  pages it needs (it used to be the next power of two, so a 36 MB photo
  took 64 MiB), freed with MEMORY_UNMAP. Up to 16 MiB of freed blocks are
  kept for the next ones of the same size (a video's frames), and
  MEMORY_RESIZE grows a block where it is when nothing is after it, so a
  `Vec` that keeps growing seldom moves.
- **Forgotten by the right cores.** Before an unmapped page's frame is
  reused, every core that may still have it in its TLB must forget it.
  Each core says which page tables it has loaded (set before it loads
  them), and only the cores with the app's tables loaded are asked: an
  app with one thread asks none.
- **A system call can't be pulled out from under.** If one of an app's
  threads gives back memory another's system call is reading a file into,
  the copy into it stops there and the call fails, rather than the
  kernel crashing (see [An app's memory in a system call](#an-apps-memory-in-a-system-call)).
  (The app's own code touching freed memory still crashes the app, as it
  should.)
- **A share for each app, and the kernel's own.** An app can have up to
  three quarters of the computer's memory, and 1/32 of it (16 to 256 MiB)
  is the kernel's alone, so an app that asks for everything gets a failed
  allocation and the kernel goes on.
- **Files a piece at a time.** Reading a file reads the disk as it's
  asked for, straight into the app's buffer; writing one goes to new
  clusters a megabyte at a time, which become the file's when it's
  closed. Encrypted files are sealed in 64 KiB pieces for this. A file
  open in one app can't be deleted or replaced by another meanwhile.
- **The kernel heap shrinks back.** Every few seconds, free stretches of
  256 KiB and up give their pages back.

In QEMU (512 MiB of RAM), `bigtest`: 96 MiB freed took the computer's
memory in use from 138 MiB back to 42; a 100 MiB file (bigger than files
could be before) was written in 2.0 s and read back in 0.2 s, using a few
megabytes of memory; a `Vec` grown a byte at a time to 40 MiB never
moved; 150 buffers given back under reads into them left the kernel
running.

### Waiting for a lock

The kernel's locks are held for a moment, so a thread that finds one taken
looks again until it's let go of. But a thread can lose its turn while it
holds one. Everyone who wants that lock then spends their own turn, 20 ms,
looking at it, and only when all have had theirs does the one who can let
go of it run again. With a few threads that's rarely noticed. With the 150
of Chrome for Windows it was most of what the processors did: of samples of
where they were, 9 in 10 were in the kernel, nearly all of them in such a
loop (or in the timer's interrupt, in the middle of one), for the heap's
lock, the drive's or its controller's, and none in the work the locks are
for.

So two things (`sync.rs`, `scheduler.rs`):

- who waits looks 64 times, a microsecond or so, then lets other threads
  run, and looks again on its next turn (with interrupts off it only
  looks, as no thread is switched away from then);
- who has the heap's lock, which everything needs, isn't switched away from:
  the core counts how many such holds there are (`Cpu::staying`), and the
  timer's interrupt puts the switch off until the last is let go of, a
  moment later. A thread that waits for the heap's lock may be switched
  away from as any other.

A page in Chrome took 77 seconds instead of 385 after that, and a hundred
threads looking up a file at once do about as much in a second as one
alone, or more, where they did an eighth of it or less (`linuxtest crowd`,
see [Testing](testing.md)).

### Starting programs, one core or four

Four shells that each started programs one after another got through no
more of them in a second than one did. Counters in the kernel (how often
each lock was taken, held and waited for, and how long each step of a start
took; they aren't in the source) said why, in QEMU with four processors, for
`ls /bin | wc -l` in BusyBox's `sh`, two programs and 85 files looked at:

- **It read the drive 360 times**, though nothing had changed: a file's
  first bytes for each `lstat` (they say whether it's a symbolic link or a
  sealed file) and each program's start. Nine tenths of the time went on
  that, and the drive's port does one thing at a time, so four shells waited
  for each other.
- Behind it, each path's folders were copied to look one name up (1,383
  copies), the heap's one lock was taken about 26,000 times, whole programs
  were copied to be started, and each ended thread's stack was unmapped,
  which every core had to be interrupted for.

So now what a file starts with is kept as its folder is (`fat.rs`), names
are found in the kept folder itself, a program's file is read through the
page cache and only as far as its headers, and what every start needs, heap
blocks, frames and stacks, is mostly at hand on its core. All of that is
only used while it's true: what's kept of a file goes when it's written,
renamed or deleted (`tests/fat-starts`, see [Testing](testing.md)). In QEMU
with the laptop plugged in, a round took 38 ms before and 0.8 ms after, and
with four shells at once 43 ms and 0.3 ms
([how it was measured](testing.md#measuring-how-long-programs-take-to-start)).
With four, the lock waited for most is now the drive's volume's, held for
each name looked up.

### Time

Everything goes by one count of nanoseconds since Genesis started
(`time.rs`): sleeps and time-outs, the desktop's frames, Linux's clocks,
the wall clock. It's the processor's cycle counter (TSC) that counts it,
read where the time is asked for. Before, the first core counted its
timer's interrupts, 1,000 a second; those it was too busy to take, or that
a virtual machine wasn't given the processor for, were time lost: QEMU's
guest clock ran a third slow with the PC idle, and up to 16 times slow
with it busy. The interrupts still come, to end sleeps and take turns, but
how many there were doesn't matter: each core's looks at what time it is.

- **How fast it counts** the processor says (CPUID leaf 0x15), or the
  virtual machine (leaf 0x40000010). If neither does, it's measured while
  starting against a timer whose speed is known (the ACPI power-management
  timer, or the HPET) for a fiftieth of a second, three times, and again
  after some seconds, over all the time since: the longer, the less it
  matters if a virtual machine is held up between reading one and the
  other. Where the timer itself is slow to read (a virtual machine's, on a
  laptop that runs slowly to save its battery), it's measured for longer.
  The time goes on from where it was, at the new rate.
- **It never goes back.** A core that starts compares its counter with that
  of the one that started it, by asking 300 times over: if they agree,
  what it answers always lies between what the asker reads before and
  after. If they don't, how far apart they are is made up for, and no time
  is given out that's earlier than the last one given to anyone. Checked
  by a thread on each core reading it at once (`linuxtest`).
- **Sleep** (suspend-to-idle) doesn't stop the counter. Should it ever have
  stopped or begun again, the time goes on from where it was, and how long
  the sleep was, by the clock chip, is added to Linux's CLOCK_BOOTTIME.
- **Where the counter isn't steady** (the processor doesn't say it's
  invariant), the first core's interrupts are counted as before. QEMU is
  told to say it is (`run.ps1`: `+invtsc`), which it leaves out by itself
  as such a guest can't be moved to another PC.

### Nothing to do

A laptop's battery lasts by how long its processor sleeps, and how deeply:
each core left alone, then what they share, then the memory controller.
Whatever wakes a core, if only to find there's nothing to do, costs that.
So Genesis doesn't look whether there's work: it's told.

- **No core ticks without work.** A core with nothing to run stops its
  tick. The one that sleeps last sets its timer, once, for the next thing
  that's due (a thread's sleep ending, a Linux program's alarm), so of all
  the cores one wakes for it; the rest sleep until something for them
  comes. (Where the cycle counter isn't steady the first core's ticks count
  the time, so that one goes on.)
- **How deeply** is chosen from how long the sleep should be: from C1E to
  C10, those the processor lists, each where it's worth its cost (Linux's
  figures for the same processors). A core that's been woken again and
  again lately, by two programs answering each other, say, sleeps lightly,
  and only deeply once that's over.
- **Threads that serve others wait by a bell** (`bell.rs`): whoever has
  work for one rings, an interrupt too. The desktop's is rung by keys, the
  mouse, programs' new pictures and the like, so it draws a frame when
  there's something new to see, and only while something moves does it draw
  one after another. The network's, Wi-Fi's, Bluetooth's, USB's and the
  sound mixer's threads work the same way, and USB controllers interrupt
  instead of being asked every 4 ms.
- **What must be looked at now and then** is, at the same moments: waits of
  10, 50 or 100 ms end at whole multiples of that, so the processor wakes
  once for all of them.
- **The sound card stops** 2 seconds after the last sound, and starts again
  with the next. Running, it reads memory all the time, if only silence.
  Its codec, which drives the speakers, goes to its low-power state (D3) 3
  seconds later.

`wakeups 10` counts for 10 seconds how often the cores went to sleep and
which threads ran. See [limits](limits.md#kernel) for what still wakes them
without need.

## System calls

System calls (`syscall.rs`) are the only way apps can reach the kernel.
Apps make them through the `genesis` library (`user/`), where every call
that can fail returns a `Result`: [Writing an app](writing-apps.md) lists
what it offers.

### An app's memory in a system call

Many system calls read or write the calling app's memory: a file read
into its buffer, a path, a structure. Another thread of the same app can
take that memory away while the call is using it, perhaps while the call
waits (a read waiting for a pipe): `munmap` it, `mprotect` it, or give a
block back (MEMORY_UNMAP). Since part 85, that can't stop Genesis:

- **Checked, then copied.** The kernel checks the memory first
  (`check_user_memory`: in the app's half, there, and allowed; written
  only if it's writable), but never keeps a reference into it. It copies,
  through `usercopy.rs`, the only code that touches an app's memory: one
  `rep movsb` for copies both ways, and one `lock cmpxchg` for `futex`'s
  FUTEX_WAKE_OP. Each copy checks again just before it starts.
- **A fault there isn't the kernel's.** Each of those two instructions
  has a way out. A page fault at one, at an address in the app's half,
  goes to the fault handler (`interrupts.rs`). A Linux program's page is
  first given as the program's own fault would give it (a page it has but
  hadn't touched, or one shared after `fork`), and the copy goes on.
  Otherwise the instruction goes to its way out, and the copy says how
  much it didn't do. The call fails with "bad memory address" (a Linux
  program gets EFAULT). Any other page fault in the kernel still stops
  Genesis. The shell's `mem` counts the copies stopped short.
- **Read first, copied after.** A call that may wait reads into the
  kernel's own buffer and copies out after (a file, a socket, a
  terminal), and a write copies the app's bytes in first. Pipes are
  copied straight in and out, a piece at a time as room comes: what a
  read couldn't put in place stays in the pipe, and a write counts what
  went before (EFAULT if nothing did), as Linux does.
- **Write-protect on every core.** The kernel faults too when it writes
  a read-only page (CR0's WP bit; a core starts without it). So a page
  made read-only or `PROT_NONE`, or shared after `fork`, is never written
  behind the app's back.

Why this way. The other way was to put a page in: on such a fault, map
a spare page where the memory was, let the copy finish into it, and take
it away when the call returns. Genesis did that for its own apps' blocks
(`Process::fill_hole`, since part 69). For Linux programs it doesn't
hold up. While the call runs, the program's other threads would find a
page where they unmapped one, and allocators often map new memory right
where they just unmapped some. A page made read-only or `PROT_NONE`
still holds the program's data, so there's nothing to swap in. Copies
with a way out are how Linux does it: each call's change is small and
local, the fault handler's part is a few lines, and the program sees
what Linux would give it. Genesis's own apps use the same paths, so
`fill_hole` is gone: a read into a block given back meanwhile fails,
rather than finishing into a fresh page.

Where it still differs from Linux:

- A write that copies the app's bytes in before it waits (to a file, a
  socket or a terminal) writes them all, even if they're unmapped while
  it waits, as if the unmapping came after the call.
- A read from a socket, a terminal or a pseudo-terminal whose buffer
  goes while it waits loses what it read; Linux keeps it for the next
  read.
- A copy already under way can still read memory made `PROT_NONE`
  (Genesis keeps those pages, only out of the program's reach), where
  Linux would stop with EFAULT. (The check before each copy sees it.)

`linuxtest` checks it: a write into a full pipe, waiting, whose buffer is
unmapped gets EFAULT (and from a half-full pipe, a short count); a read
waiting for a pipe into memory unmapped, made `PROT_NONE` or made
read-only gets EFAULT, and the next read gets what came; and a 1 MiB
read from `/dev/zero` and write to `/dev/null`, whose buffer's last page
another thread keeps unmapping and mapping again, get all or EFAULT each
time (the copy itself meets the hole: `mem` counts them).

## Linux programs

Since part 70, a program file without Genesis's ELF note (the `genesis`
library puts one named "Genesis" in every Genesis program) runs as a
Linux program:

- **Started as Linux starts one.** It isn't relocated (one built to run
  anywhere relocates itself), and its stack holds the number of
  arguments, pointers to them and to the environment's variables, then
  the auxiliary vector: where its program headers are, the page size, its
  entry point, 16 random bytes, its name. A program that uses shared
  libraries names its loader (`PT_INTERP`, such as
  `/lib/ld-musl-x86_64.so.1`): that's loaded too, at the start of the area
  for blocks of memory, and starts first (told where it is, `AT_BASE`),
  to load the libraries and then the program (glibc's and musl's work).
  One built to run anywhere is loaded at 4 MiB.
- **Linux's system calls.** Each thread says whether it runs a Linux
  program (each core keeps that for the thread it runs), and their calls
  go to `linux.rs`, which answers over 100 of Linux's x86-64 calls with
  Genesis's own: files and folders (with `getdents64`, `stat` and `ioctl`
  for the terminal), memory, time, futexes, `uname`, `getrandom`. Errors
  are Linux's numbers. One Genesis doesn't have answers ENOSYS, and the
  terminal says so once.
- **Its memory, in areas** (`linux/memory.rs`), each with what may be done
  with it: made by `mmap` (anywhere, or where the program says,
  `MAP_FIXED`, replacing what's there) and `brk`, changed by `mprotect`,
  cut by `munmap` (a hole in the middle too), moved by `mremap` (its page
  table entries, not its bytes). Memory that isn't a file's gets a page
  only when it's first touched, by the program (the page fault fills it,
  and it goes on) or by a system call (`check_user_memory` does), so
  loaders' and allocators' big reservations cost nothing; `madvise`'s
  `MADV_DONTNEED` gives pages back. Memory the program may do nothing
  with (`PROT_NONE`) keeps its pages, out of its reach. A file's pages
  are the page cache's (below). The stack is 8 MiB, as Linux's. A file open
  to write, mapped shared, is shared memory, filled from the file, which
  every program mapping that file then gets (wineserver keeps state in
  files its programs map). From then on that memory holds the file for
  whoever has it open too (`files::Edited`): Wine's web cache writes its
  index so, maps it again to check it, and gave up on finding the old one.
  As on Linux, a mapping keeps the file open (`files::Edit`), its
  descriptor closed or not, so what's written to the memory is saved to
  that file, wherever it's been moved by then, and to no other that has
  taken its name. Shared memory mapped private shows the
  memory's own pages, read-only and copy-on-write, so the program sees
  others' writes until it writes to a page and gets its own: Linux's way,
  which Wine counts on (its programs read the session's state, which
  wineserver writes, through such a mapping).
- **Files mapped share a page cache** (since part 96; `fs/cache.rs`). A
  file on a drive that a Linux program maps (`mmap`: loaders map
  libraries so, and Wine every Windows DLL), and the program and loader
  Genesis starts for it, are no longer read in whole and copied for each
  program. Each page is read from the drive when it's first touched (by
  the program, or a system call for it; the page fault reads 64 KiB
  around it, with the areas' lock let go) and kept, once for each file,
  however many programs map it. A program gets the cache's frame
  read-only: mapped private, copy-on-write, so it sees the file as it is
  until it writes to a page and gets its own, as on Linux. The kernel's
  loader maps a program's and its loader's whole pages of the file so
  too (a page two segments share, and the one where the file's part ends
  and zeros start, are still copied). A file is cached by where it is,
  and fs.rs says when that changes: written (a writer finishing, an
  editor saving, a shared writable mapping's memory with it, `write`), the
  new contents are cached at once, nothing reading it meanwhile, and the
  pages programs have mapped are read again where they are, so they see
  the change; moved or replaced while programs have it open, what's
  cached of it goes with it (it follows the file, not its name: fs.rs's
  `follow`); deleted, or moved when nothing has it open, it's forgotten.
  While programs have a file mapped, it's in use by a claim of its own,
  as a reader's: writing to it goes through an editor (see files.rs),
  whose save the cache reads again; deleting it moves it aside under a
  hidden name until the last mapping goes, so what they haven't touched
  yet is still there to read.
  Pages only the cache has go back when memory runs short (before a
  program would eat into the kernel's reserve, and before the kernel's
  heap would fail), and count against a program only once it maps them.
  Encrypted files are cached opened: the key is kept in memory from
  sign-in until Genesis stops, and so are they (files sealed whole,
  before part 69, are copied as before). `mem` says how big the cache
  is, and `/proc/meminfo` too (`Cached`). A file's frames are kept in
  one index for it (a frame number for each page), and a window is read
  straight into a run of frames that become its pages, so the cache
  takes next to nothing from the kernel heap. In QEMU (`-Memory 2G`, 4
  cores, WHPX), in host time (the guest's clock runs unevenly), against
  part 95 (files copied whole), each run in turn on the same disk; the
  new prefix with a test kernel (kept outside the repository) whose cache
  could be switched off and on in one boot, before file sharing; the USB
  SSD and foot on part 83:

  | | Files copied whole | With the page cache |
  |---|---|---|
  | A new Wine prefix (`rm -rf /data/.wine; wine cmd /c echo hi`), the test disk in the build machine's memory | 130 and 196 s (the host busier for the second) | 91 and 105 s |
  | The same on part 83, the test disk on a USB SSD | 686 s | 206 to 263 s |
  | `wine cmd /c echo hi` just after starting Genesis | 10.6 to 15.6 s | 13.4 and 18.0 s |
  | `wine notepad` until its window shows, just after | 21.7 and 29.6 s | 20.3 and 28.7 s |
  | Wine's processes with Notepad up (`VmRSS`, shared pages in each) | 528 to 537 MB, Notepad's 293 MB | 142 and 145 MB, Notepad's 64 MB (and 104 MB cached) |
  | `foot` until its window shows, from memory / from the USB SSD (part 83) | 0.8 s / 15.9 s | 0.9 to 1.4 s / 0.8 to 1.6 s |

  Where reading the drive costs, only the pages touched are read, once.
  Where it costs next to nothing, programs start about as fast either way
  (the timings move with the build machine's load more than that), but
  Wine's processes take a quarter of the memory.
- **Equal pages are kept once** (`process/merge.rs`). Programs that read
  the same file into memory of their own (Wine does with every Windows DLL
  whose parts don't start at whole pages in the file, Chrome's 303 MB one
  among them) have the same pages, each its own; and many pages are all
  zeros. A thread of the kernel's looks for those, as Linux's KSM does, but
  in every Linux program, not only where one asked. A page that hasn't
  changed since the last round (its checksum is kept, and the CPU's
  "dirty" bit says it wasn't written) and may have an equal is
  write-protected in every program that has it, every core forgets it
  could write there, and only then is it compared, whole, with the one
  kept: a checksum only says which to compare. Equal, it's replaced by the
  one kept, read-only and copy-on-write, as after `fork`; a write by the
  program or a system call gives it a page of its own. Never pages of
  files, shared memory, or ones a device or the kernel uses.
  It costs little: with half the memory free, a twentieth of one core, and
  only when no thread waits for one; more as memory gets short, and as
  much as it takes when a program waits for memory. Rounds that found
  little come less and less often, and pages that keep changing are
  skipped. `mem` and `/sys/kernel/mm/ksm` say what it has saved, as of the
  last round. With Wine's Notepad open twice in a VM with 1 GB, 738 MB is
  free instead of 714; with four, 674 instead of 632. The thread itself
  ran for 0.2 s in all meanwhile. Whether programs start any slower hasn't
  been measured.
- **Memory running out** (`linux/oom.rs`). Linux programs are promised
  more memory than there may be, and take it as they touch it. When a page
  can't be had, what only the page cache holds goes first, then a round is
  made for equal pages, while the program waits. If that isn't enough, the
  Linux program with the most memory is ended with SIGKILL, as on Linux,
  and it's said, on the terminal and in the log, which and why. They leave
  twice the kernel's reserve, so the desktop and Genesis's own apps, which
  are never ended for it, have some to go on with. One program may have
  three quarters of the memory: one that reaches that is ended itself.
- **Where its files are** (`linux/paths.rs`). Genesis's drives are where
  they are (`/data`); every other top folder (`/bin`, `/lib`, `/usr`)
  is in `/data/linux`, where a Linux system's files are unpacked (`/` lists
  both). Symbolic links, which FAT doesn't have, are small files marked
  with FAT's "system" attribute, holding `!<symlink>` and the target (as
  Cygwin keeps them): a path is looked up whole first (a link can only be
  its last part, as it's a file), and only if that fails, a part at a time
  for a link on the way. An open file's inode comes from its path, as
  loaders use it to tell whether they have a library already. Since part
  83, a name with characters FAT can't have (`" * : < > ? \ |` and
  control characters; Wine names its drives' links `c:` and `z:`) keeps
  each as a stand-in from Unicode's private use area, U+F000 plus the
  character, as Windows' own Linux (WSL 1) does on NTFS, and gives them
  back in listings and paths. Files and folders have
  extended attributes (`linux/xattr.rs`; programs' own, `user.`): FAT has
  no place for them, so each file's are in a companion beside it,
  `.genesis-attributes.NAME`, which `fat.rs` renames, moves and deletes
  with it and leaves out of listings. The file itself always goes first,
  as safely as without one: a power cut may part it from its attributes,
  but not lose it. A companion is read and changed through `fs::Kept`
  only, which finds an open file's wherever it's been moved, and holds
  moves and deletions off meanwhile; no program can open one. Wine keeps a
  Windows symbolic link so (a file named `NAME?`, its target in an
  attribute), and which files are hidden, and asks for both of every file
  it looks at. Files are the user's alone (mode 0600, or
  0700 for programs and folders), as wineserver insists its folder is.
- **What Linux keeps that Genesis didn't.** A system call leaves the
  program's registers as they were, but for RAX (the result), RCX and R11,
  as Linux does: `syscall_entry` saves every one of them at the top of the
  thread's kernel stack (`Registers`), and puts back what's there as the
  call returns, so a call can change where the program goes on. Each
  thread has its FS base (`arch_prctl`), its thread-local storage, loaded
  on every switch, and since part 83 its GS base too (`ARCH_SET_GS`, where
  Wine keeps each Windows thread's TEB), in the CPU's KERNEL_GS_BASE
  while it runs, which `swapgs` makes GS on the way back. A program built
  to be loaded anywhere (PIE) is loaded at 0x5555_5555_4000, where Linux
  puts one: Wine's loader keeps the low 1.6 GiB for Windows programs.
- **Processes** (since part 72; `linux/processes.rs`). `fork` (and
  `vfork`, and `clone` making a process) copies the program without
  copying its memory: both share every page, each marked read-only and
  copy-on-write (bit 10 of the page's entry), and a frame's other owners
  are counted (`memory::share_frame`); the first to write gets a copy of
  its own (`Process::linux_fill`, from the page fault or
  `check_user_memory`), or just the page back if the other has let go of
  it. So a shell that copies itself to run another program costs next to
  nothing. The copy's thread starts from the same registers (RAX 0),
  vector registers and FS base, its open files shared. `execve` loads the
  new program (a `#!` script runs its interpreter) and, once the call has
  let go of the old one, switches the thread to it
  (`scheduler::replace_process`): the process keeps its number, parent,
  folder, and open files but those marked close-on-exec. Each process has
  a number, a parent, a process group and a session; when one ends, its
  parent is sent SIGCHLD and woken, and `wait4` collects how it ended;
  orphans become the children of process 1, which stands for Genesis's
  shell and forgets them as they end. Its open files go as it ends, so the
  other end of a pipe hears at once.
- **Signals** (`linux/signals.rs`). Sent signals are kept in the process
  table, each process's in a word of bits (with those it blocks, catches
  and ignores), so they can be sent from anywhere without allocating: the
  keyboard's interrupt sends Ctrl+C's. A signal is seen to as a system
  call returns: a handler gets Linux's frame on the program's stack (its
  registers, blocked signals and `siginfo`), and `rt_sigreturn` puts the
  registers back; a call that was waiting when it came says EINTR, or
  starts again if the handler asked (`SA_RESTART`). One the program does
  nothing about does what Linux does: nothing, or ends it.
  A program that's busy gets its signals at once too, not at its next
  system call: every interrupt that came while the program ran looks for
  one as it returns, and one sent from another core interrupts the core
  the thread is on (`scheduler::nudge`); the handler's frame then has the
  program's registers as the interrupt found them, all of them, below the
  128 bytes under its stack pointer that are its own (the "red zone").
  .NET's garbage collectors stop every thread so, busy ones too: Wine
  makes Windows' SuspendThread of a signal. A signal that the handler
  blocked comes as the handler returns. A new thread is in the table of
  threads before any core can run it (`scheduler::spawn_linux`), so one
  sent as soon as `clone` returns finds it, and is handled first thing.
  Since part 83, a program's own faults go to its handlers, as Wine needs
  (it makes Windows' exceptions of them): a page fault is SIGSEGV with the address and
  whether the page was there, `int3` SIGTRAP, a bad instruction SIGILL,
  dividing by zero SIGFPE; the frame holds the error and trap numbers and
  CR2 as Linux's does, and its vector registers (as `xsave` lays them
  out, AVX's too, marked as Linux marks them), put back by
  `rt_sigreturn`, which returns with every register as the frame says
  (`iretq`, not `sysret`, as RCX and R11 are the program's then). An
  alternate stack (`sigaltstack`, SA_ONSTACK) takes the frame when asked.
- **Pipes and waiting** (`linux/pipes.rs`). A pipe holds up to 64 KiB; a
  reader waits for something (or the end, once every writer has closed),
  a writer for room (or gets EPIPE and SIGPIPE once every reader has).
  `poll` and `select` wait on pipes, the terminal and files at once. Every
  wait notes itself as waiting before it looks, so nothing that happens
  in between is missed, and a signal ends it (`scheduler::block_for`,
  which `wake` cuts short).
- **The terminal** (`linux/terminal.rs`, `console/grid.rs`). A program run
  from Genesis's terminal gets the terminal: its process group is the
  terminal's (a shell gives it to the job it runs), and Ctrl+C sends that
  group SIGINT. It reads lines (shown as typed, Backspace and Ctrl+U
  editing them) or, if it asks (`TCSETS`), each key as it's pressed, the
  arrows and Home, End and Delete sent as a terminal's codes. What it
  writes goes to the screen, which is a grid while it has the terminal:
  the codes terminals have understood since the VT100 (and xterm added)
  move the cursor, clear, colour, scroll part of the screen and show a
  second screen for full-screen programs, and the terminal answers where
  its cursor is. Rows that scroll off the top go into the terminal's
  history; when the program ends, what's on the screen does, and the
  shell's lines go on below.
- **The network** (since part 73; `linux/sockets.rs`). A Linux program's
  sockets are Genesis's own TCP and UDP: a connection is made without the
  program waiting on the network's lock (it notes itself on the
  connection, and the network's thread wakes it when something comes),
  and the C library asks the name server itself, the one the network gave
  Genesis, which `/etc/resolv.conf` names. A server waits for connections
  (`listen`, `accept`): from this computer itself, through the loopback
  (packets to 127.0.0.1 or to its own address go round without reaching
  a card, handled at once), and from others only on a port the user
  opened (`firewall open`). `alarm` and `setitimer` send SIGALRM from the
  first core's timer. `statfs` tells a drive's free space: FAT's free
  clusters, counted once (a pass over the FAT) and kept up to date after.
- **Threads** (since part 74; `linux/threads.rs`). `clone` with
  CLONE_THREAD starts another of the scheduler's threads in the same
  process (a worker, as Genesis's own programs start), on the stack the
  program gave it, from the same registers (RAX 0), vector registers and
  FS base (or the one it asked for), so its memory, open files and signal
  handlers are shared. Each thread notes itself before running any of the
  program's code: its number (from the same numbers as processes'), the
  signals it blocks (Linux keeps them per thread), those sent to it alone
  (`tgkill`), and the word to clear when it ends: cleared, and a futex
  waiter woken, which is how `pthread_join` waits. `exit` ends one thread
  (the first waits instead, while others run: the process ends with the
  last), `exit_group` all of them; `execve` ends the others first. A
  signal sent to the process wakes all its threads, and whichever doesn't
  block it takes it. Futexes also requeue and `WAKE_OP`; `membarrier`
  interrupts every other core.
- **Sockets between programs** (since part 75; `linux/unix.rs`). A
  socket's name is a file (`bind` makes it: FAT has no sockets, so it's a
  small file marked as a link's is, holding a random number that a table
  of named sockets is kept by; `ls -l` shows an `s`), or an abstract name
  in that table only. What's sent waits in the receiving end's queue,
  up to 256 KiB: a stream's bytes joined, or each message whole, with the
  open files it passes (SCM_RIGHTS) and who sent it. A connection is
  made at once, two queues, the server's end waiting in its listener's
  backlog until `accept` takes it. A received file is a new descriptor
  for the same open file, as `dup` makes. `socketpair` makes two ends
  the same way.
- **Windows, through Wayland** (since part 76; `gui/wayland/`,
  `linux/memfd.rs`). Shared memory (`memfd_create`) is pages it keeps,
  a share of each taken by every program that maps them (MAP_SHARED):
  marked SHARED in its page tables (bit 11, Genesis's own), so `fork`
  keeps them shared and writable, never copied. Memory mapped
  `MAP_SHARED|MAP_ANONYMOUS` is the same with no descriptor: a program
  and the copies it makes of itself have it in common. A futex in shared
  memory is known by where it is in the computer's memory, not by program
  and address, so one program's wakes another's. The desktop's Wayland
  server is a kernel thread listening on `/run/wayland-0` (a Unix socket
  the kernel owns), which reads every program's requests without waiting
  on any (it notes itself on their sockets, and sleeps until one has
  something), keeps each program's objects by number, and sends events
  back as far as each takes them. A toplevel's first commit is answered
  with a configure; once acknowledged, each picture committed is copied
  from the program's memory into its window (the part its geometry says
  is the window), the buffer given straight back; the desktop shows the
  copy, and as it does, the frame callbacks are done, so a program draws
  as fast as the desktop shows. The user resizing a window is a
  configure with the new size; closing it, the toplevel's `close`.
  Since part 77, the keyboard and the mouse: a program asking for a
  keyboard is given an XKB keymap (the US layout, written out whole, in
  sealed shared memory), and each key the window in front gets is sent
  as its Linux key code (scancode set 1's, for the main keys) pressed and
  let go, the modifiers held around it. The desktop tells windows when
  they come to the front and leave it (keyboard enter and leave), and
  when the mouse leaves their content; the mouse's moves, left button
  and wheel go to the window under it. xdg-decoration tells programs
  Genesis draws the title bar, and a program's name for itself
  (`set_app_id`) gives its window's icon. Since part 78, real programs:
  `wl_data_device_manager` and `wl_subcompositor` are there (taken, doing
  nothing yet: programs need them to start), and shared memory is made a
  page at a time as it's touched, and mapped so (a terminal reserves 512
  MiB to scroll through and touches a few).
  Since part 79, each surface keeps the picture it last committed, and
  a window shows its surface's with its subsurfaces drawn over it where
  they are (blended by their alpha, deepest last). The clipboard is
  Genesis's own: a program copying text (`set_selection`) is asked for it
  through a pipe the kernel reads (its copy then done with), and each
  change of Genesis's clipboard, from whichever program, is offered to
  every program as a new `wl_data_offer` (objects the server makes,
  numbered from 0xFF000000), the text written into the pipe each gives
  to paste. The right and middle buttons go to the window under them
  (`App::other_button`), and Ctrl with a letter, which Genesis passes on
  as its control code, as that letter's key with Ctrl held. `trace
  wayland` logs every request and event.
  Since part 80, menus (xdg_popup) are placed by their positioner's
  rules (a rectangle on the parent, the point of it they hang from,
  which way they grow, an offset), within the area the protocol lets
  the server pick: its window. One that doesn't fit is flipped if it may
  be and fits then, and slid inside either way. A popup is drawn as part
  of its window's picture, over the window and its subsurfaces (popups
  of popups over those), so the desktop needn't know of it. The mouse
  over a popup is the popup's; one that grabs takes the keyboard, and a
  click elsewhere in the window, another window taking focus, or a
  resize, closes the window's popups (`popup_done`, topmost first).
  Since part 81, KDE's older server-decoration protocol is offered too
  (GTK 3 knows it, not xdg-decoration), so a GTK window has Genesis's
  title bar rather than its own. A clipboard copy asked for again while
  one is being read is let run to its end and dropped (a program writing
  it into a closed pipe complains).
  Since part 83, `wp_viewporter` (Wine's driver needs it): a surface's
  viewport crops its buffer and gives the size it's shown at, applied as
  the picture's copied at commit (the nearest pixel), so a viewport that
  changes nothing, as Wine's usually, costs nothing.
  Since part 84, a window whose program made no decoration object (not
  xdg-decoration's, nor KDE's) draws its own title bar and edges, as
  Wine's do: the desktop draws none of its own, only the shadow and the
  rounded corners (`App::frameless`). A program that asks for a
  decoration after its window is on screen (the protocol calls that its
  mistake) gets Genesis's title bar from then on; one that destroys its
  decoration object draws its own again. Such a program runs its window
  with xdg_toplevel's requests, which the desktop takes as `Request`s:
  `move` and `resize` (with the serial of a button press, while the
  button is held) make the desktop move the window, or resize it by those
  edges, with the mouse until the button comes up, the program seeing
  the mouse leave meanwhile; `set_maximized` and `unset_maximized` are
  answered with a configure, at the work area's size or the size before;
  `set_minimized` puts it in the dock; `show_window_menu` opens the
  desktop's menu for it; `set_min_size` and `set_max_size` limit
  resizing (asked before the window is on screen, they're kept for it).
  Configures say the window's states: maximized, snapped (`tiled_left`
  and the rest, to programs that bound xdg_wm_base 2 or later) and in
  front. Wine takes a size only with one of those or "resizing", so a
  size the desktop picks for such a window otherwise (back from
  maximized, say) is sent as a resize, and once the program has
  acknowledged it, a second configure ends the resize. The other way
  round, the window takes the size its program draws once the program
  has acknowledged the last size it was given (Wine's restore button
  puts its window back to a size of Wine's).
- **Keys held** (since part 86; `keyboard.rs`, `gui/desktop.rs`,
  `gui/client.rs`, `gui/wayland/`). The keyboard driver notes which keys
  are down (by Linux key code), so each scancode is a `Stroke`: a key
  going down, coming up, or pressed again while down (the keyboard's own
  repeating, or the USB driver's), with what it types, the modifiers and
  the time. The terminal still gets only what keys type; the desktop gets
  every stroke, and a key coming up even while the terminal is in front.
  It tells the window in front of each (`App::stroke`) unless the key was
  its own (Alt+Tab's Tab, Start's typing, the Windows keys), notes which
  window each key went down in, and sends the key coming up there; a
  window losing the keyboard hears its keys come up, with no modifiers
  held. A Wayland program hears keys go down and come up (not Genesis's
  repeats: `repeat_info` says 30 a second after 500 ms, and the keymap
  marks every key but the modifiers as repeating), and the modifiers
  whenever they change (Caps Lock as locked); entering a surface says
  no keys are held. A Genesis program that asks (`track_keys`) gets
  `KeyUp` events and `Key` events (code 0) for keys that type nothing;
  every `Key` says which key it is (`scancode`) and whether it repeats.
- **Files to change, and files replaced while open** (since part 81;
  `fs.rs`, `files.rs`). A Linux program's file opened to read and write
  (O_RDWR), or to write into as it is, is a `FileEditor`: read whole
  (under an editing claim, which nothing else shares), changed in memory,
  and written back whole when it's closed if it was changed (sealed, if
  it's on the encrypted part). One written from its start streams to the
  drive, as before, until the program seeks back, writes behind its end
  or truncates it: then what it's written is made the file, and it's
  opened as an editor (`update-mime-database` goes back to fill in its
  database's header). `rename` onto a file that's open (fontconfig locks
  the cache it replaces) moves the old one aside, to a hidden
  `.genesis-replaced-N`, its users' claims following it, and deletes it
  when the last closes it, as Linux's unnamed files go. `unlink` does the
  same. The hidden name is at the top of the drive, so the file's folder
  can be deleted too.
  Since part 83, a file made new to read and write (O_RDWR with O_CREAT
  or O_TRUNC, as `apk` unpacks) streams too, and is opened as an editor
  only if it's read back: LLVM's 189 MB library was too big to be held
  whole.
- **One file, open in several programs** (`files.rs`, `fs.rs`). An editor is
  held once for everyone who has the file open (`Edited`, found by its
  claim's number), each opening with its own position and whether it writes
  (`Edit`); it's written back when the last that writes closes it. Whoever
  opens a file that's streaming to the drive makes it an editor, and its
  writer finds itself with one the next time it uses it
  (`OpenFile::catch_up`, run whenever an open file is locked). If what it
  wrote can't be saved then (the drive is full), its next write and its
  `close` say so. A program
  that has a file open to read when another opens it to change moves over to
  the editor the same way: the reader's claim has a `Gate`, which says so. A
  save puts the file's new clusters in place while it holds the gate of
  every reader, so none reads clusters that have been given back; readers
  then find the file again. Genesis's own `copy` holds a gate for as long as
  it copies a file, and a save waits for it: a copy is all of one version.
- **Saving while it's open** (`fsync`, `fdatasync`, `msync`, `sync`,
  O_SYNC). What a program was told is saved is on the drive, and was
  before anything that came after it: a power cut leaves the file as it was
  when it was last saved, or as it's saved now, never a mix.
  - A file that's streaming to the drive has its last piece written, then
    its entry says how long it is, and it streams on. (An encrypted one's
    last piece, sealed short, is sealed again under a new nonce as more
    comes: the file starts anew, under a new prefix, from what's been
    saved.)
  - An editor's file has the pieces that changed written where they are
    (`fat/change.rs`), if they aren't many: first all of them, with where
    they go and a checksum, into a hidden file, `.genesis-changes`; once
    that's on the drive for good, into the file; and then the notes are
    struck out. Notes found whole when a drive is mounted are followed
    again from the start, if the file's still as they say it was. So a
    database's 4 KiB costs about 12 KiB of writing, not the database.
  - One with much of it changed, or encrypted (a changed piece can't be
    sealed again under the nonce it had), is written whole into new
    clusters, then its entry says so.
  - After each step the drive is asked to write what it holds in its own
    cache (AHCI's FLUSH CACHE EXT, NVMe's Flush, a USB drive's SYNCHRONIZE
    CACHE), if anything was written since it last was: a drive may write
    what's in its cache in any order. Before, saving a file wrote its entry
    without waiting for its contents, and a power cut could have left a
    name on clusters never written.
- **Renaming and deleting open files** (`files::rename`, `fs::replace`,
  `fat::Volume::replace`). Windows programs rename files they hold open
  all the time: Wine's server has a file open while it renames it for its
  program, and many programs save by writing a new file and renaming it
  onto the old one. So whoever writes to the file is held off for as long
  as its entry takes to move, and its users' claims follow it. All else
  that belongs to an open file goes by its claim's number, or by the file's
  (`st_ino`), which stay what they are: what it holds, its shared memory,
  its locks. (Someone may open it to write just as it's to be moved: that's
  looked at again once no one can.) A folder goes with all that's open in
  it the same way: everyone who writes to a file in it is held off, its one
  entry moves, and every claim on it or in it is told where it is now
  (`fs::follow`), an open folder's too (`Use::Folder`, which is in nobody's
  way), and so are the cache's pages. While something in it is being
  copied, or written by Genesis itself, it waits a while and then says it's
  busy. Linux programs make, move and delete
  files one at a time (`files::names`), so what one finds at a name is still
  so when it acts on it: one of two programs makes a lock file with O_EXCL,
  and a file just moved to a name isn't emptied by one that was to make it.
  An opening that doesn't change names doesn't wait for that; if a link took
  the file's place meanwhile, it looks again. On the drive, a
  rename writes the new entry and makes sure of it (`flush`) before the old
  one goes. Onto a file that's there, it's that file's own entry that
  changes, to say where the new contents are: one sector, which a drive
  writes all of or none of, then the renamed file's old entry goes, and
  only then are the old contents' clusters freed. (One that's still being
  written has what's written so far saved first.) If a write fails, what
  was done is undone, and the program hears of it. `tests/fat-rename`
  checks that on a drive that fails, or loses its power, after each write.
- **Locks** (`linux/locks.rs`): one list, by file (its number), owner and
  part of the file. The owner is a process (F_SETLK), an opening (F_OFD_SETLK) or an
  opening again (`flock`, which sees only its own kind). A process's go
  when it closes any descriptor of the file, as POSIX has it, and an
  opening's with its last descriptor. Those waiting are woken whenever any
  lock goes, and look again. One that has a `flock` to read and asks for it
  to write lets go of what it has while it waits, as Linux has it, so two
  who do don't wait for each other; and a thread that gets a lock while its
  process is ending lets go of it again.
- **Another program's memory** (`linux/peer.rs`):
  `process_vm_readv` and `process_vm_writev`, with which Wine's server
  does Windows's ReadProcessMemory and WriteProcessMemory. The other
  program's page is made there first, as if it had touched it itself, then
  copied through the kernel's map of all memory to a page of the kernel's,
  and from there to the caller's memory (or the other way), so neither
  program's memory is mapped into the other. What the program couldn't
  read or write itself isn't copied. Any Linux program may do it to any
  other: they're all the one user's.
- **The time of day** (`rtc.rs`) is the clock chip's, read
  once, and counted on by `time.rs` ([below](#time)). Before, each call
  took its seconds from the chip and its milliseconds from the timer, which
  don't change together, so once a second the time stepped back by up to a
  second. They are compared every 10 seconds, and the chip is believed if
  they're far apart.
- **Sandboxes, honestly refused** (since part 81). `clone` and `unshare`
  asking for namespaces answer EINVAL, as a Linux built without them
  does; `capget` says no capabilities, `capset` sets only none; and
  /proc/sys/kernel/overflowuid is there: so `bwrap` says "Creating new
  namespace failed", and glycin (GTK's image loading) runs its loader
  without one. `prctl(PR_SET_PDEATHSIG)` is kept per process and sent to
  a process when its parent ends; `close_range` closes or marks
  descriptors; /proc/self/fd links say what each is open on. An epoll
  set knows the threads waiting in it, and adding or re-arming an entry
  wakes them to look again (an async runtime re-arms from one thread
  while another waits).
- **What Genesis doesn't have, said so** (since part 82). A socket option
  it doesn't know answers ENOPROTOOPT, as an older Linux does, rather
  than "0": asked for SO_PEERPIDFD (a descriptor for the process at the
  other end), "0" was taken for descriptor 0, which zbus closed once its
  D-Bus handshake was done: first a GTK program's terminal, then whatever
  had taken number 0 since (the file a picture was being copied from,
  so the copy read its own socket and waited forever). A timerfd set
  again wakes the threads waiting on it, to wait for its new time.
- **Waiting, Linux's newer ways** (since part 78; `linux/events.rs`). An
  epoll set notes which descriptors to watch and for what, without
  keeping them open; waiting on it looks at each as `poll` does
  (edge-triggered: reported as each becomes ready), sleeping until one
  changes or a timer watched goes off. An eventfd is a counter, a timerfd
  a timer counting how often it's gone off. The
  signal masks `epoll_pwait`, `ppoll` and `pselect6` are given hold while
  they wait. A futex wait woken by something else returns 0, as Linux
  allows (EINTR only for a signal: a C library's semaphore gives up on
  EINTR).
- **Hearing what's done to files** (inotify; `fs/watch.rs`,
  `linux/inotify.rs`). Whoever changes a file says so, where it's done: `fs`
  for names (made, moved, deleted) and for what's written whole, `files`
  for files open in programs. So a Linux program hears what Genesis's own
  do too. Watches are kept by place, as claims are, and follow what's moved;
  a deleted file's last until it's closed. Each watcher has the events it
  hasn't read (16,384, then it's told some were lost), the same one twice in
  a row once. Genesis's hidden files aren't told of. With nothing watched it
  costs a look at a number.
- **Processor time** (`scheduler.rs`). As a thread's turn ends, how long it
  was is added to what it has had, by `time.rs`; the turn that's still going
  on is added when it's asked for. Between the program's own code and the
  kernel it's shared by where the timer's interrupts found it, as Linux
  does it. A thread that ends leaves its to its process, and a process its
  own and its children's to the parent that waits for it. `clock_gettime`,
  `getrusage`, `times`, `wait4` and /proc tell it; Task Manager shows the
  same.
- **Pseudo-terminals** (since part 78; `linux/pty.rs`). `/dev/ptmx` makes
  one; what its master writes is typed on its terminal (`/dev/pts/N`) as
  the terminal's settings say, Linux's line discipline as Genesis's own
  terminal has it, and what's written to the terminal the master reads.
  A session that takes it (`setsid`, TIOCSCTTY) finds it at `/dev/tty`;
  its foreground group gets Ctrl+C's signal and SIGWINCH. The master
  closing hangs the session up; the last of the terminal closing makes
  the master's reads say EIO.
- **Windows programs, through Wine** (since part 83). Wine 11 (Alpine's
  `wine`, built for Wayland) runs as the Linux program it is: a
  `wineserver`, and a `wine-preloader` for each Windows program, which
  maps Windows DLLs (Wine's own, built as Windows files) where Windows
  would and runs them. Besides what's above, it needed `getpriority`,
  `setpriority`, `sched_setaffinity` and `preadv`/`pwritev` (and their
  `2`s) answered. And the kernel's own
  writes into a program's memory (a system call's answer) now take a
  page back as the program would, when it was made copy-on-write
  meanwhile: a thread waiting in `read` while another forked (Wine
  starting a service) stopped Genesis, as the answer went to a page
  `fork` had made read-only (`interrupts.rs`).
- **Sound** (`linux/sound.rs`, part 87). ALSA's kernel interface, the device files
  alsa-lib opens, written from Linux's `asound.h` and its sound core's
  behaviour. `/dev/snd/controlC0` names the card ("Genesis", a driver
  name alsa-lib has no settings for, so its `default` is the card through
  `plug`, which converts what the card doesn't take, not through `dmix`,
  which mixes in the program with shared memory and semaphores) and its
  one stream; `/dev/snd/pcmC0D0p` plays. Each open is a stream of its
  own, its sound a queue in Genesis's mixer (`audio.rs`), so programs
  play at once without mixing for themselves. A program narrows what it
  wants (HW_REFINE): masks and intervals of values, narrowed by Linux's
  rules between them (a frame's bits are a sample's times the channels,
  a buffer's frames its periods' times a period's, a time is frames over
  the rate...), applied in Linux's order until nothing changes; then
  HW_PARAMS picks one of what's left as Linux picks. The card takes 16,
  24 and 32 bits and floats, one or two channels, 8 to 192 kHz, and a
  buffer at least twice as long as the mixer writes ahead of the card
  and 20 ms more (48 ms ahead on the laptop, about 90 in QEMU, whose
  card moves in big steps): less, and the mixer would run out between a
  program's writes. What's written (WRITEI_FRAMES, copied a piece at a
  time as room comes, or written into the buffer the program maps and
  its pointer moved with SYNC_PTR) is made
  16-bit stereo and resampled to 48 kHz (linearly, in fixed point: the
  kernel has no floating point) and queued; before START (or the start
  threshold) it's held. Where the card is (the "hardware pointer") is
  what the mixer says hasn't been heard yet, so it moves as the card
  plays; a stream played out stops as Linux's does: drained, or run dry
  (XRUN, then EPIPE until PREPARE). Waiting for room (a write, `poll`,
  DRAIN) looks again as often as the time it should take, at most every
  10 ms, as the card's clock isn't quite the processor's. The status
  and control pages aren't mapped (ENXIO), so alsa-lib asks for them with
  SYNC_PTR, as it's made to. REWIND takes back what the mixer hasn't
  mixed yet. There's no recording, PAUSE, or mixer controls (the volume
  is Genesis's own). Every ioctl's request is now taken as Linux takes
  it, its low 32 bits: musl passes it as a C `int`, sign-extended, so
  one with its top bit set (every ALSA request that reads, TIOCGPTN)
  came with the upper half all ones, and matched nothing. And futexes
  that pass priority on (FUTEX_LOCK_PI and its kind) say EOPNOTSUPP
  rather than ENOSYS: musl tries one to see whether a mutex can pass
  priority on and hands the error back, and libpulse (which Wine tries
  before ALSA) takes only "not supported" calmly, aborting on ENOSYS.

  Real Windows programs (7-Zip, Notepad++, PuTTY) needed more, as on
  Linux: a read or write of a file moves all that's asked (up to Linux's
  2 GiB less a page), a piece of 1 MiB at a time (`in_pieces`), as Wine
  reads each section of a Windows DLL with one `pread` and doesn't read
  on after a short one (7z.dll's code, 1.3 MB, ran into zeros); `fstat`
  says when a file was changed, as `stat` does (fontconfig threw away its
  caches when an open one's time was 0, and looked at every font again
  in every program, each of Wine's too; Wine's folder records wine.inf's
  time, so one made before updates itself once); a process may have 4096
  files open (Wine's keep a descriptor for many of their handles); and
  `/sys/devices/system/cpu/online` says which processors there are (Wine
  answers Windows programs' GetLogicalProcessorInformation from it).

  32-bit Windows programs run in the same 64-bit process, as Wine 11's
  WoW64 runs them: Wine switches the processor to 32-bit code itself (a
  far return to code segment 0x23) and back (to 0x33), with no system
  call. So the segment table (`gdt.rs`) has Linux's user segments in
  Linux's places: 32-bit code at 0x23, data at 0x2B, 64-bit code at 0x33
  (`sysret` takes the last two from STAR, built from the first), and
  entries 12 to 14 for the running thread's own segments. Wine's 32-bit
  code finds its TEB through FS, a segment Wine asks for with
  `set_thread_area` (`linux/tls.rs`), which it calls the 32-bit way, with
  `int 0x80`: so that gate may be used from ring 3 now, and answers
  `set_thread_area` and `get_thread_area` only (anything else, ENOSYS; a
  Genesis program using it is ended as a crash). A program may make only
  what Linux allows there: data segments, 32-bit, present, ring 3, never
  64-bit code, at entries 12 to 14 only. Every user segment's base and
  limit are 32-bit, so 32-bit code reaches only the program's own memory
  below 4 GiB, through its own page tables. Each thread keeps its three
  segments and the selectors its code left in FS, DS and ES (Wine loads
  its data segment into DS and ES for 32-bit code, once, and counts on
  them staying): put in its core's table, and the selectors loaded again,
  as the scheduler switches to it (FS with no segment gets `arch_prctl`'s
  base, which setting clears the segment, as on Linux); a thread or
  process it starts gets them, `execve` clears them. A signal's frame
  keeps which code segment the program was in, and `rt_sigreturn` takes
  back 0x33, or 0x23 with an address below 4 GiB (above it, the program
  ends with SIGSEGV): any other segment becomes 0x33, so a frame can't
  name the kernel's, and its return (`iretq`) can't fault in the kernel.
  AMD's processors allow `syscall` from 32-bit code: that goes to its own
  entry (CSTAR), which says ENOSYS; `sysenter` has no code segment to go
  to (a fault, the program's).

Tried in QEMU: `programs/linuxtest` (a Linux program of Genesis's own, made
with no library and Linux's calls only) passes all its checks, and BusyBox
1.35's static build runs `ls`, `cat`, `cp`, `mv`, `rm`, `find`, `du`, `wc`,
`sort`, `head`, `tail`, `grep`, `sed`, `awk`, `tr`, `seq`, `expr`,
`md5sum`, `sha256sum` (the same as on the build machine), `gzip` and
`gunzip` (the round trip gives the same file), `tar`, `hexdump`, `stat`,
`touch`, `date`, `id`, `free`, `uptime` and `sh -c` scripts with loops.
Since part 71, Alpine 3.25's mini root filesystem, unpacked into
`/data/linux` by BusyBox's `tar` (340 links among its files), runs its own
programs on musl: its BusyBox, `apk info` (with OpenSSL's and zlib's
libraries), `getconf`, and musl's loader listing `apk`'s libraries; its
`tar` unpacks Debian 13's glibc, whose loader runs GNU `hello` and lists
its libraries. Since part 72, Alpine's shell runs in Genesis's terminal
with its line editing: pipes (`ls /bin | wc -l`), loops, `#!` scripts,
background jobs, `tar czf` and `tar xzf` (through a pipe to another
process), Ctrl+C interrupting `sleep`, `ps`, and `vi` (editing and saving
a file), `less` and `top` on their own screens. Since part 73, Linux
programs reach the network: `wget` downloads, `nslookup` looks names up,
and `apk update` and `apk add nano` install Alpine's packages over HTTPS.
Since part 74, they start threads: `xz -T0` compresses with one per core,
and the file comes back the same. Since part 75, they talk through
sockets on this computer: BusyBox's `syslogd` keeps `/dev/log`, and
`logger` writes to it. Since part 76, they show windows: `waylandtest` (a
Wayland program of Genesis's own, with no library) opens one, draws into
shared memory, and draws 60 frames, each as the last is shown. Since part
77, `waylandtest keys` gets what's typed in its window and the mouse's
clicks and wheel. Since part 78, Alpine's own Wayland programs run: `wev`
(the event viewer, whose libxkbcommon reads Genesis's keymap: Shift+H is
`H`) and `foot`, a terminal, with Alpine's shell in it, in colour and
bold, with Noto Sans Mono; `apk add foot` (20 packages, thousands of
files) takes 40 seconds in QEMU where it was minutes. Since part 84,
Windows' Notepad, through Wine, has one title bar, Windows' own, and is
moved, maximized, restored, resized and closed by it. Wine's own 32-bit
`cmd` and Notepad run too, and Notepad++'s 32-bit installer (made with
NSIS) installs the 32-bit Notepad++ and starts it.

## Floating point in apps

The kernel is built for `x86_64-unknown-none`, without SSE: it never has
vector registers of its own to save, and the few routines that use them
(the desktop's pixel code, SHA) save the program's first. Apps are built
for `x86_64-unknown-linux-gnu` instead, only for its hardware floating
point (SSE2) and its prebuilt `core` and `alloc`: they're `no_std`, linked
by Rust's own lld with no C library or dynamic loader, into the same
position-independent ELF files as before (`.cargo/config.toml`,
`run.ps1`). The kernel keeps each app thread's x87, SSE and AVX registers
(`vectors.rs`), new threads start with every floating-point exception
masked, and stacks start aligned as the ABI wants, so the compiler's SSE
code just works. Code shared with the kernel picks hardware instructions
with `#[cfg(target_feature = "sse")]` (genesis-svg's square root).

In QEMU on the i7-12650H (release builds, the same steps run back to back
twice, QEMU on the performance cores), against the soft-float builds
before part 67:

| | Soft float | Hardware |
|---|---|---|
| JavaScript number loop (`js/bench/loops.js`) | 1232 ms | 523 ms |
| JavaScript calls, closures, arrays, properties | 201-737 ms | 158-612 ms (1.2-1.3x) |
| JavaScript JSON, regex, strings | 169-574 ms | about the same |
| A LaTeX paper's pages 1-3 in PDF | 103, 63, 85 ms | 58, 42, 48 ms |
| A spec's page 2 in PDF | 188 ms | 108 ms |
| Release notes' pages 1-2 in PDF | 125, 58 ms | 102, 42 ms |

## Using every core

Apps share one pool of threads, a thread per core
(`genesis::thread::parallel`, see [Writing an app](writing-apps.md)).
Video's VP9 and AV1 decoders split each frame over it. Since part 68:

- **JPEG** (genesis-image, for Photos, Browser, Settings and PDF): the
  inverse DCT, chroma upsampling and colour run on every core, a band of
  rows each, after the (serial) reading of the compressed data. Reading
  Huffman codes takes one table lookup for codes up to 9 bits, and the
  inverse DCT is integer (the Loeffler-Ligtenberg-Moschytz factoring, as
  libjpeg's accurate one), so it's quick in the kernel too, which has no
  floating point. Colour is libjpeg's rounding: on a 9-megapixel photo,
  97.8% of pixels are exactly libjpeg-turbo's (the rest 1 or 2 off).
- **PDF**: the pages in view are drawn first (a page alone gets every
  core for its pictures), then up to three screenfuls below at once, each
  on a thread with its own `Document` over one shared copy of the file
  (`Document::open_shared`), so Page Down finds them ready.

In QEMU on the i7-12650H (4 virtual cores, the same steps run back to
back, QEMU on the performance cores), against part 67:

| | Part 67 | Part 68 |
|---|---|---|
| The kernel decoding the wallpaper at sign-in | 508 ms | 49 ms |
| Photos decoding a 9-megapixel JPEG | 604 ms | 369 ms |
| The same on the build machine, 4 threads | 215 ms | 74 ms |
| PDF, the pages below the view | one at a time | 3-4 in about the time of 2 |

## Smooth drawing

The heaviest drawing (frosted glass, fading popups in and out, dimming the
screen for Task View, stretching windows as they open and close, shadows)
uses the processor's SSE instructions, four pixels at a time, from
hand-written assembly in `gfx/` that gives exactly the same pixels as the
plain version. `gfxbench` in the terminal times each job both ways. On an
i7-12650H, frosting a panel the size of the launcher takes 0.8 ms instead of
2.3 ms, and dimming the whole screen 0.95 ms instead of 4.6 ms: SSE is 2.5
to 5 times faster, well inside the 6.9 ms a frame lasts at 144 Hz.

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
- The processor runs at the speed the firmware left it: on the Victus,
  turbo (4.6 GHz busy). Turning on Intel's Speed Shift, balanced, held it
  at 2.9 GHz, so Genesis leaves it off. The boot log and the hardware
  report say how fast a core runs when busy.
- The touchpad is read every 2 ms while a finger's on it: it sends about
  every 8 ms, and a report read a whole wait late moves the pointer
  unevenly. The hardware report says how evenly its reports came and how
  long each read took.
- `frames` in the terminal shows how long the desktop took to draw
  since you last asked, part by part (wallpaper, windows, shadows, the
  shelf, the island...), with the longest frame, how many took longer
  than a 144 Hz refresh, the waits between frames while things moved,
  and how long each app took to open (the hardware report includes it); and `.\tests\frames-bench.ps1` measures four everyday
  situations headless. In QEMU on that i7, a frame takes about 0.5 ms
  while the pointer moves along the shelf or drags a window, and the
  first frame after signing in about 4 ms (it was 150 ms while it read
  the icons). In Browser, **Ctrl+Shift+P** says how long its own
  drawing took (in the status bar and the terminal).

## Graphics: the GPU

Genesis draws everything with the processor, into the framebuffer the
firmware (UEFI's GOP) left on screen. The Victus has two graphics chips:
Alder Lake-P's own (Intel UHD Graphics, Xe-LP, also called Gen12; PCI
`8086:46A3` at 00:02.0) and an NVIDIA RTX 3050. Genesis's GPU driver is
for the Intel one, and leaves the NVIDIA one alone. QEMU has no Intel
GPU, so the driver is tested in two ways: its steps run against a
simulated GPU on the build machine (`gpu/`, `cargo test -p genesis-gpu`),
and on the laptop itself, by hand. Nothing in it runs unless asked: at
boot Genesis only reads the chip's PCI configuration.

### How the chip is reached

- **Registers.** BAR0 (16 MiB) holds the registers in its first half (the
  ones used are below 2 MiB) and the GGTT's entries in its second half.
  BAR2 is the aperture: the processor's window onto the start of the
  GGTT's addresses (where the firmware's framebuffer usually is).
- **Stolen memory.** RAM the firmware sets aside for the chip (where
  BDSM in the PCI configuration says, as big as GMCH_CTRL says). The
  framebuffer and the GGTT's entries live there.
- **Forcewake.** Between jobs the chip sleeps (RC6), and its registers
  read as 0. Asking a power domain (render, GT, media) to stay awake is a
  masked write of bit 0 to its register, then waiting for its
  acknowledgement (50 ms at most, with Linux's fallback bit if it's
  slow). Which register needs which domain comes from i915's table for
  Gen12 (`intel_uncore.c`).
- **GGTT.** The chip's global page table: up to 4 GiB of addresses, an
  8-byte entry (a page's address, bit 0 for present) per 4 KiB page. The
  display, the engines' status pages, rings and contexts are reached
  through it.
- **PPGTT.** Each context's own 4-level page tables, laid out as the
  processor's are. Commands such as the blitter's are given addresses in
  them.
- **Engines.** Render (RCS), blitter (BCS), video decode (VCS) and
  video enhancement (VECS). Each runs commands from a ring in memory.
  Since Gen8 rings are given to an engine through execlists: the driver
  writes a context's descriptor (where its image is, and how its addresses
  work) to the engine's submit queue (ELSQ on Gen11 and later), and the
  engine says what it did in its context status buffer (CSB).

### Stages

1. **Find it and read it** (written, waiting for a laptop test): find the
   chip on PCI, map BAR0, read what it is (graphics and display versions
   from its PCI ID, its revision, the GGTT's and stolen memory's sizes),
   its fuses (slices, dual subslices, EUs, which video engines are there),
   its clocks (crystal, the lowest and highest GPU speeds, the speed now),
   RC6, and what the display is showing (plane 1 on pipe A: size, stride
   and GGTT address, against where Genesis draws). Forcewake is taken and
   given back, each wait with a time-out. The `gpu` command does this; the
   hardware report includes it once `gpu` has run.
2. **One engine** (written, waiting for a laptop test; only with `gpu
   blit`): put a few pages into unused GGTT entries (above the aperture,
   checked to be unused first); build a context image for the blitter (a
   page for the context's own status, then its registers as Gen12's copy
   engines lay them out: i915's `gen12_xcs_offsets`), a ring and a 4-level
   PPGTT for a 64 x 64 test buffer; turn execlists on for the blitter (the
   legacy ring mode off, `RING_HWS_PGA` set); submit through the ELSQ; run
   `MI_NOOP`s, a store to show the commands ran, an `XY_COLOR_BLT` filling
   the buffer, and a flush with a store after it; then check every pixel.
   Every wait has a time-out. If the engine doesn't finish, the driver
   stops its ring, resets just the blitter (`GDRST`) and says what its
   registers showed. The pages stay the GPU's until restart, as the engine
   was told about them.

   **The render engine too** (written, waiting for a laptop test; only
   with `gpu render`): both engines set up as they'd run programs' work,
   and brought back from work that never ends: see
   [below](#running-work-on-the-engines).
3. **2D for the desktop** (written, waiting for a laptop test; only with
   `gpu flip` and `gpu screen on`): the desktop's frames copied by the
   blitter and shown by page flips, in the mode the firmware set, so
   nothing half drawn is seen: see
   [below](#the-desktop-on-the-screen-by-the-gpu). The blitter doesn't
   blend, so frosted glass and shadows stay on the processor until stage 4
   (or a compute kernel). Setting modes of Genesis's own (other
   resolutions, an external screen) is a separate step: the display's
   power wells, PLLs and eDP panel power, and the DMC firmware for
   low-power states.
4. **3D and Vulkan.** The render engine is ready for it (stage 2); what's
   left is the 3D pipeline's state and a shader compiler for the EUs'
   instruction set. The realistic way: give Linux programs
   the interface of one of Linux's Intel drivers (`/dev/dri/renderD128`:
   buffers, address spaces, submissions, waits), so Alpine's own Mesa
   (iris for OpenGL, ANV for Vulkan) drives the chip, with Genesis's
   kernel doing memory, contexts and submission as in stage 2: see
   [Programs on the GPU](#programs-on-the-gpu-mesas-intel-drivers-a-design). Genesis's own apps would then reach
   Vulkan the same way. Firmware: Linux runs Alder Lake-P with the GuC
   (submission and power management), the HuC (media) and the DMC
   (display power), all in linux-firmware (`i915/adlp_guc_70.bin`,
   `i915/tgl_huc.bin`, `i915/adlp_dmc.bin`). Execlists work without the
   GuC, so stages 1 to 3 need none of them; any download needs the
   user's OK first.

### Running work on the engines

[`engine`](../gpu/src/engine.rs) does what i915's execlists back end does,
cut down to an engine with one thing to do at a time. It's what `gpu
render` tries on the real chip, and what runs programs' batches on the
simulated one.

- **Setting up** ([`settings`](../gpu/src/settings.rs)): the cache settings
  (PAT and MOCS), i915's workarounds for this chip and for each engine
  (each named by its number where it's set), and which registers a
  program's batches may use. Each is read back; what didn't take is said.
  The chip is kept awake while engines run, as one that sleeps would lose
  all this, unless its sleep was turned on ([below](#sleeping-between-jobs)).
- **A context** ([`context`](../gpu/src/context.rs)) is what an engine
  keeps of a program between its batches: a page of its own, then its
  registers and state (14 pages on the render engine, 2 on the blitter),
  laid out as i915's `gen12_rcs_offsets` and `gen12_xcs_offsets` say. The
  engine fills most of it itself the first time, and saves it when the
  context leaves. Two short batches it runs whenever the context comes
  back drop what may be old, as i915's do.
- **A job** is commands in the context's ring: drop what the caches may
  hold that's old (`PIPE_CONTROL` or `MI_FLUSH_DW`), store "started", start
  the program's batch without privileges, flush what it wrote, store the
  fence's number, and MI_USER_INTERRUPT. The context goes to the engine
  through the ELSQ, and the driver waits for the fence, then for the
  engine to say in its CSB that it saved the context.
- **Time-outs.** Every wait has one: 5 s for a program's batch, half a
  second for the driver's own, 50 ms for a context to be saved. A context
  that's late has its engine reset, alone, as i915 does it (stop the
  ring, wait for pending power messages, ask through `RING_RESET_CTL`,
  then `GDRST`), and is made anew; the other engine goes on. If the engine
  doesn't say that it's ready, it isn't reset: i915 notes that a reset in
  the middle of a batch can hang the computer on some chips. Then, or if
  the reset fails, nothing more is run until restart, and memory the
  engine could still reach isn't given back.
- **Memory given back.** Before a buffer's or a context's pages are anyone
  else's, they're taken out of the page tables or the GGTT, and the
  engine is told to forget its translations (`GEN12_GFX_TLB_INV_CR` and
  the blitter's). If it doesn't say it has within 4 ms, they're kept.

**What may be written.** Every register the driver writes on a real chip
is in a table ([`writes`](../gpu/src/writes.rs)), with i915's name for it,
what it's for, and which of the terminal's commands writes it. The kernel
refuses any other, and the command's report says so. A test runs each
command against the simulated chip and compares: a register written but
not listed fails it, and so does one listed but never written.

**The simulated chip** checks what a real one would do rather than taking
anything: registers read as 0 without forcewake; memory is seen past the
processor's caches, so a missing flush shows; addresses go through the
GGTT and the program's own page tables, with translations held until
they're invalidated; a context image, a ring or a command that isn't as
the chip needs it is an error; so are a reset without the steps before it
(it takes the engine's settings with it), and memory given back that an
engine or the display may still look at. It doesn't draw.

### Sleeping between jobs

The GT (the engines, their caches and most of their registers) can go
without power while it has nothing to do: RC6. The chip keeps what it was
set to in memory the firmware set aside, and the processor's package
reaches its own deep idle states only then. [`sleep`](../gpu/src/sleep.rs)
does what i915's `gen11_rc6_enable`, `intel_rc6_park` and
`intel_rc6_unpark` do. It's written and waiting for a laptop test, so it's
off until `gpu sleep on`, and until then the driver only reads how the
firmware left it.

- **Turning it on**: every part of the chip is woken (the GT, the render
  engine, each video engine the fuses say is there), and what the firmware
  had is written down. Then RC6 goes off, how long the parts must be idle is
  set, and which of them may lose their power alone. At last the GT is told
  to sleep, and let go.
- **Looking whether it works**: the counter of how long it slept
  (`GEN6_GT_GFX_RC6`, in units of 1.28 us) must go up; it must wake when
  asked, and still know what it was set to; and it must sleep again once
  it's let go. If not, the firmware's settings go back.
- **With work**: before an engine gets any, the GT is woken and left to its
  own timers; once no engine has any, it's told to sleep at once and let
  go. After each nap the driver checks that the engine still has its status
  page, and gives it nothing if it doesn't.

`gpu` and `power` say how much the GT slept: that counter always answers
and wakes nothing. Nothing reads it before one of them is typed.

### What the display allows

While the screen is lit, how deep the memory and the processor's package may
sleep is up to the display as well. `gpu` says how the firmware left that,
and what i915 would set instead ([`panel`](../gpu/src/panel.rs)); nothing of
the display's is written.

- **Watermarks.** The display reads its picture into a buffer and shows it
  from there. For each of the memory's six sleep levels the plane has a
  watermark: how full the buffer must be for the memory to be away for so
  long. A level that's off isn't gone to. Firmware often sets only level 0,
  which is all it takes for a picture. `gpu` lists what's set, asks the
  processor's power controller how long each level takes, times a few
  pictures for the panel's speed, and works out i915's values from that
  (`skl_compute_plane_wm`, `skl_wm_check_vblank`), for the part of the buffer
  the firmware gave the plane.
- **The panel refreshing itself (PSR).** Whether it's on, and whether the
  firmware's table ([`vbt`](../gpu/src/vbt.rs), found through the OpRegion
  the PCI configuration points to) says this panel can. The panel itself is
  asked over the link's AUX channel, whose registers would have to be
  written, so it isn't.
- **The display's own sleep (DC5, DC6)**: whether it's allowed, how often
  it happened, and whether the DMC firmware it needs is there.

What turning them on would take, in the order of how much:

1. *Watermarks*: the plane's levels 1 to 5, those for the memory changing its
   speed, and IPC, taken up with the next page flip. One that's too low
   shows as flicker, and going back is writing the old ones.
2. *PSR*: a driver for the AUX channel, to ask the panel and turn it on
   there; and the desktop shown by page flips, as the chip notices those and
   not what the processor draws straight into the framebuffer.
3. *DC5 and DC6*: PSR, Intel's DMC firmware (a download), and a hand in the
   display's power wells, which the driver has left alone so far.

### The desktop on the screen by the GPU

Without it, the desktop draws what changed straight into the framebuffer
the firmware set up. With `gpu screen on` ([`screen`](../gpu/src/screen.rs),
and `kernel/src/gpu/screen.rs`):

- the desktop draws in a **picture** of its own in ordinary memory;
- the blitter **copies** what changed of it (`XY_FAST_COPY_BLT`, up to 64
  areas at once, more become one) to one of **two buffers**, the one that
  isn't on the screen, along with what changed the time before, which that
  buffer missed;
- a **page flip** ([`display`](../gpu/src/display.rs)) shows that buffer:
  one write, of its address to `PLANE_SURF`, which the plane goes over to
  at its next vertical blank. `PLANE_SURFLIVE` says when it has, and only
  then is the other buffer drawn in again. In the GGTT each buffer starts
  at a multiple of 16 KiB and has 168 pages before and after it that are
  there too, as the display may read ahead (i915 sees to both).

**Only on a plain screen.** Before the first flip the driver reads how the
firmware set the display up, and leaves it alone unless pipe A's plane 1
shows plain rows of 32-bit pixels, as big as what Genesis draws and at the
address it draws at, and neither compression (FBC) nor the panel's
self-refresh (PSR) is on. Nothing of the display is ever written but
that one address and its interrupt masks: not its power, clocks, links or
mode.

**Interrupts** ([`interrupts`](../gpu/src/interrupts.rs)) come by message
(MSI) and only end a wait early. The kernel's handler turns all of the
chip's off with one write and wakes the thread that waits; that thread
finds out what it was, turns them on again, and looks at the fence in
memory or at `PLANE_SURFLIVE` to see whether its wait is over. If three
waits in a row end without one, or a hundred come for nothing, the driver
gives them up and looks once a millisecond instead.

**Going back.** The firmware's picture stays in place all the while, and
the desktop goes back to drawing on it whenever anything goes wrong: a
copy or a flip that takes longer than 100 ms, or an engine that has to be
reset. So it does before the computer sleeps, restarts or turns off, and
a crash puts it back first of all, so that its message can be read. The
first 15 seconds are a trial: unless `gpu screen keep` is typed, the
screen goes back by itself. Memory the chip may still be using (if a
flip back never happened, or a reset failed) isn't given back till the
restart.

**Without the chip**, `gpu screen sim` does all this with the simulated
one, whose screen is copied to the real one, and `gpu screen sim stuck`
has its blitter get stuck after 60 frames, to see the desktop carry on.

### 3D drawn by the processor

Since part 99, Linux and Windows programs draw 3D: OpenGL, and for
Windows programs Direct3D, with Mesa's llvmpipe, which does the GPU's
work on the processor. It's Alpine's own Mesa (26.3.2, with LLVM 23,
on the test disk since Wine came): llvmpipe compiles each shader with
LLVM into the processor's vector instructions, and draws on every core.

- **Linux programs** reach it through EGL. In a Wayland window, Mesa
  draws into shared memory (`wl_shm`) and attaches each frame to the
  program's surface, as any Wayland program does; EGL's surfaceless
  platform draws off screen, with no window.
- **Windows programs**: winewayland gives Wine's OpenGL (WGL) the same
  EGL, and wined3d turns Direct3D 9 to 11 into OpenGL (9 was tried).
- **What Genesis needed**: only `mincore` (Linux's call 27, asked for
  while a window was drawn). The rest (threads, futexes, shared memory,
  `mprotect` for LLVM's code, Wayland's frame callbacks) was there.

`tests/3d` has the programs that showed it (built on the build machine
by `tests/3d/build.py`, run in QEMU by `tests/3d/checks.ps1`): `gltest`
(EGL, OpenGL with shaders and depth, in a window or off screen),
`wgltest.exe` (WGL, OpenGL 1.1's fixed functions) and `d3d9test.exe`
(Direct3D 9's fixed functions). Each spins a cube or a grid of them,
`gltest` and `wgltest` check their first frame holds cubes (not only
the background), and all say how many frames a second they drew, by the
processor's cycle counter.

In QEMU, on four virtual cores of the i7-12650H (WHPX; QEMU's processor
has no AVX, so llvmpipe works in 128-bit SSE vectors), with the host 17%
busy on average (26% for the rows of 400 cubes; one other Genesis VM
running beside), timed by the cycle counter (QEMU's guest clock ran
slow then), not waiting for the screen:

| Program | Draws | Size | Frames a second |
|---|---|---|---|
| `gltest`, off screen | 1 cube | 640 x 480 | 1057 |
| `gltest`, off screen | 1 cube | 1280 x 720 | 547 |
| `gltest`, off screen | 400 cubes | 1280 x 720 | 120 |
| `gltest`, in a window | 1 cube | 640 x 480 | 874 |
| `gltest`, in a window | 400 cubes | 1280 x 720 | 177 |
| `wgltest.exe` (Wine, WGL) | 1 cube | 648 x 485 | 510 |
| `wgltest.exe` | 400 cubes | 648 x 485 | 68 |
| `d3d9test.exe` (Wine, wined3d) | 1 cube | 648 x 485 | 177 |
| `d3d9test.exe` | 400 cubes | 648 x 485 | 92 |

Off screen, `gltest` waits for each frame to finish (`glFinish`); why
400 cubes drew faster in a window wasn't looked into. `wgltest` sends
every vertex as a call of its own (`glVertex3f`), through Wine. The host's load
moves them all: with it 44% busy (other sessions' builds and VMs), the
first was 639. Waiting for the screen (swap interval 1, Wine's
OpenGL's own unless a program asks otherwise), frames come at the
desktop's pace, which in QEMU followed the guest's clock when that still
counted ticks: 122 and 13 a second in two runs.

On the laptop llvmpipe would use AVX2 (256-bit vectors, twice QEMU's)
and more than QEMU's four cores; it hasn't been measured there. What it's
for: programs that draw a little 3D, as these do. Modern games need the
GPU, which Genesis doesn't draw 3D with yet (below); none was tried.

### Programs on the GPU: Mesa's Intel drivers (a design)

To draw on the GPU, Linux programs (and Wine's, through them) would use
Mesa's own Intel drivers, as on Linux: iris for OpenGL, ANV for Vulkan.
They don't touch the chip themselves: they ask a kernel driver, through
a device file, for memory, address spaces and submissions, and write the
GPU's commands (and compile its shaders) themselves. So Genesis would
give Linux programs the interface of one of Linux's two Intel drivers,
backed by its own GPU driver. What follows comes from Linux's interface
headers (`include/uapi/drm/i915_drm.h`, `xe_drm.h`) and its xe driver's
device list. Mesa's own source is behind a bot check, so which calls it
makes, in which order, was recorded rather than assumed (stage B2, below).

**Finding the device.** A render node, `/dev/dri/renderD128` (character
device 226:128), opened by programs that draw but don't set modes.
DRM's VERSION call names the kernel driver (`i915` or `xe`), which says
which interface to speak; libdrm's `drmGetDevice2`, which programs use to
find GPUs, reads `/sys/dev/char/226:128/device/` (the PCI vendor,
device, revision and address).

**Two interfaces.**

| | i915 (Linux's default on Alder Lake-P) | xe (Alder Lake-P only when forced) |
|---|---|---|
| What the chip is | GETPARAM (chipset ID, revision, ...), QUERY (topology, engines, memory regions) | DEVICE_QUERY (engines, memory regions, config, GTs, topology, engine cycles) |
| Memory | GEM_CREATE(_EXT), GEM_MMAP_OFFSET then mmap, SET_DOMAIN, WAIT, BUSY, MADVISE, USERPTR | GEM_CREATE, GEM_MMAP_OFFSET then mmap |
| Address spaces | VM_CREATE / VM_DESTROY, contexts made with one (CONTEXT_CREATE_EXT, SETPARAM) | VM_CREATE / VM_DESTROY, VM_BIND (map and unmap buffers where the program asks) |
| Work | EXECBUFFER2: a list of buffers (at fixed addresses, "softpinned"), the batch, fences | EXEC_QUEUE_CREATE, then EXEC: a batch address and fences |
| Waiting | GEM_WAIT, and DRM's syncobjs | WAIT_USER_FENCE, and DRM's syncobjs |

Both share DRM's own calls: closing buffers (GEM_CLOSE), syncobjs
(fences as handles: create, wait, signal, reset, timelines), and PRIME
(a buffer as a dma-buf file, to hand to the desktop or another program).

**Which: i915's.** On paper xe's fits Genesis better: the program picks
every GPU address and asks for it with VM_BIND, which is what
[`gpu::vm`](../gpu/src/vm.rs) does, and there are no relocations or
caching domains to emulate. But Alpine's Mesa (26.3.2) was shown both, on
the simulated Alder Lake-P:

- as i915's, `iris` starts without a word of complaint, makes its context
  and sends its first batch;
- as xe's, it says *"Support for this platform is experimental with Xe
  KMD, bug reports may be ignored"* (Linux's own xe drives this chip only
  when forced: `require_force_probe` in its `xe_pci.c`).

And what made i915's look the worse fit turns out not to matter: on this
chip `iris` gives every buffer its GPU address itself (softpinned), so the
batch comes with a list of buffers and where each goes, which is bound as
VM_BIND would. It asks for no relocations, and moves each buffer to the
processor's caching domain once, when it's new.

**Memory.** On an integrated GPU every buffer is ordinary memory: pages
a program owns (counted in its share, like its other memory), mapped
twice, into its own address space (mmap of the render node at the offset
GEM_MMAP_OFFSET gave) and into its GPU address space (by the batch that
first uses it). The
processor and GPU share the last-level cache, so most buffers are
write-back and coherent; the cache setting is the PAT index in each
page's entry ([`ppgtt`](../gpu/src/ppgtt.rs)).

**Keeping programs apart.** Each program's GPU address space is a PPGTT
of its own, holding only its own pages ([`vm`](../gpu/src/vm.rs) tests
this against the simulated GPU: the same address in two spaces reaches
different pages, and neither reaches what only the other has). Its
batches run as unprivileged batch buffers (started from its own address
space by the kernel's ring), so the command streamer refuses them GGTT
access and privileged registers; the GGTT holds only the kernel's own
pages (rings, context images, status pages). A context that runs too long is preempted, then
its engine reset and the context banned (i915 calls this "hang
detection"; Genesis already resets the blitter alone in stage 2). Freed
buffers' pages are unbound, the GPU's TLB invalidated, and only then are
the pages given back.

**Fences.** Each submission ends with a store of a sequence number
(`MI_FLUSH_DW` on copy engines, `PIPE_CONTROL` on the render engine) and
an interrupt; the interrupt handler signals the submission's syncobjs and
wakes their waiters. Until interrupts work, polling with a time-out (as
stage 2 does) is enough to start.

**Showing it.** A Wayland program hands its buffers to the desktop as
dma-bufs (`zwp_linux_dmabuf_v1`, and `wp_linux_drm_syncobj_v1` for its
fences). Being RAM, the desktop can map and composite them with the
processor at first, as it does `wl_shm` buffers now.

**Firmware.** None for this: execlists submit without the GuC (Linux
uses the GuC on Alder Lake-P; Genesis doesn't have to), and Mesa's 3D
drivers need neither the HuC (media) nor the DMC (display power).

**Stages.**

- **B1, done (hardware-free):** a program's GPU address space
  (`gpu::vm`): buffers bound and unbound at the program's addresses,
  page tables made and given back, tested against the simulated GPU's
  own walk of the tables.
- **B2, done (hardware-free):** the render node in the Linux layer,
  answering from the simulated chip (see below).
- **B3, half done:** programs' batches run
  [on an engine](#running-work-on-the-engines), with contexts, fences and
  resets of their own; so far the simulated chip's, which goes over their
  commands and draws nothing. On the laptop, once `gpu render` has worked
  there: the same node answering from the real chip; `eglinfo` names iris
  and a triangle draws.
- **B4:** dma-buf sharing with the desktop, batches that run while their
  program goes on (each call waits for its batch now), several programs'
  at once. (Interrupts, time-outs and resets are there.)
- **B5:** Vulkan: ANV (Alpine's `mesa-vulkan-intel`, a download that
  needs the user's OK) and Wine's Vulkan, which its own vkd3d turns
  Direct3D 12 into; Direct3D 9 to 11 on Vulkan rather than OpenGL needs
  DXVK (Windows DLLs from outside, also a download).

### The render node: `/dev/dri/renderD128`

Stage B2 of that design. It isn't there unless someone types `gpu node
on` in the terminal: Mesa takes a render node as soon as it sees one, and
what answers now is a **simulated** Alder Lake-P, which checks what a
program would have the GPU do, and draws nothing. `gpu node off` takes it
away again, and Mesa draws with the processor as before.

- **The calls** are in the hardware-free half
  ([`gpu/src/node`](../gpu/src/node/mod.rs)), tested on the build machine:
  DRM's own (`calls.rs`: VERSION, GET_CAP, GEM_CLOSE, PRIME, syncobjs with
  their timelines) and i915's (`i915.rs`: GETPARAM, QUERY, buffers, address
  spaces, contexts, EXECBUFFER2, waits, reset statistics). Every structure
  a program passes is read and checked field by field, flags Linux doesn't
  know are refused as Linux does, and one program's handles, buffers,
  spaces and fences are no use to another. What Genesis hasn't got is
  answered as an i915 without it would: no userptr, no tiling by fences,
  no PXP, no performance counters.
- **The kernel's half** (`kernel/src/linux/drm.rs`) gives it a program's
  memory, descriptors, and buffers: each is shared memory like `memfd`'s,
  sealed against shrinking, so `mmap` and PRIME work as they do there. In
  `/sys` it makes up what libdrm and Mesa's loader read:
  `/sys/dev/char/226:128/device/` with `vendor`, `device`, `revision`,
  `subsystem_*`, `uevent` and `drm/`.
- **The driver** between them is the one a real chip gets
  ([above](#running-work-on-the-engines)): a program's context has its
  image, its ring and its fence, and a batch that gets stuck has the
  engine reset. `gpu node` says what the simulated chip made of it all.
- **The simulated chip** ([`gpu/src/sim.rs`](../gpu/src/sim.rs)) goes over
  each batch command by command, through the program's own GPU page tables:
  every command must be one Gen12 has, of the right length and in memory
  that's bound; stores, loads, register moves, jumps and nested batches are
  done, drawing is counted. A batch that reads what isn't bound, uses the
  GGTT, waits for what never comes or doesn't end is *stuck*, costs its
  context, and says where and why.
- **The recording.** Each call goes to the serial port as a line (`[gpu]
  gltest: I915_GEM_CREATE_EXT 64 KiB -> handle 6`), and `gpu calls` shows
  the last 30 (`gpu calls all`: the last 6000). Calls the node doesn't
  know are noted with their numbers and answered ENOTTY.

What `iris` does as it starts (recorded with `tests/3d`'s `gltest`):
VERSION; GETPARAM (revision, timestamp frequency, context isolation and a
few it can do without), QUERY (topology, memory regions, engines; the
hardware configuration table and the GuC's version, which this chip's i915
hasn't got without the GuC); the aperture's and the GPU address space's
sizes; one GEM_CREATE to try tiling with; whether syncobjs can be waited
for; then a context with an address space of its own, some twenty buffers
of 4 KiB to 2 MiB, all write-back, and a batch for the render engine with
14 of them, waited for by a syncobj. That first batch is 216 commands,
three of them draws (`3DPRIMITIVE`), and the simulated chip goes through it
to its end. About a hundred calls in all. `gltest` then says that nothing
was drawn, which is so.
