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

## What's in it

- **A desktop of its own, "Glass"**: frosted capsules either side of a
  Dynamic Island, a shelf, a launcher with search, Control Center, Task
  View, windows that snap, dark and light, and everything moving on
  springs. ([Using Genesis](docs/using-genesis.md))
- **Apps**: Browser, Notes, Code, Photos, Music, PDF, Calculator, Video, Paint and Bounce,
  with Files, Task Manager, Settings and a terminal. ([The
  apps](docs/using-genesis.md#apps))
- **A web browser** with tabs, bookmarks, cookies and a cache, that loads
  pages without making you wait, lays out their style sheets as boxes
  (floats and positioning included) and runs their scripts on Genesis's
  own JavaScript engine. ([Browser](docs/browser.md))
- **Networking**: its own TCP/IP and TLS 1.3 and 1.2, over a network
  cable, a phone's USB tethering, or (new) Wi-Fi on Intel's AX211.
  ([Networking](docs/networking.md))
- **Security**: programs kept apart, a lock screen, encrypted files, a
  firewall with no open ports, and Secure Boot with Genesis's own key.
  ([Security](docs/security.md))
- **Video and sound**: VP9 and AV1 video with Opus sound, and MP3, FLAC,
  WAV and Ogg Opus music, from decoders of its own. ([Video in
  Genesis](docs/video.md), [Music](docs/using-genesis.md#music))
- **Text** in any size, shaped for Devanagari, Gurmukhi and Arabic as well
  as Latin. ([Text and fonts](docs/text-and-fonts.md))
- **Linux programs** run as they are: static ones such as BusyBox, and a
  Linux system's own, which use shared libraries (Alpine's with musl,
  Debian's with glibc), its files unpacked in `/data/linux`. They start
  threads and other programs, pipe between them, talk through sockets and
  open windows on the desktop (Wayland: Alpine's `foot` terminal runs), so
  a Linux shell works in
  Genesis's terminal, with its line editing, Ctrl+C and full-screen
  programs (`vi`, `less`, `top`), and they reach the network, so `apk add`
  installs Alpine's packages. Their system calls are answered by
  Genesis's own kernel (no Linux code in it).
  ([Linux programs](docs/using-genesis.md#linux-programs))
- **Real hardware**: it has run on one real PC so far, an HP Victus 15,
  with Secure Boot on. ([Genesis on a real PC](docs/real-hardware.md))

![The launcher, grown out of the island: search, the apps and every other program](docs/start-menu.png)

![Notes and Photos snapped side by side, with Calculator in front](docs/snap.png)

![Control Center: network, dark mode, Focus, the firewall, brightness and volume](docs/control-center.png)

## Run it

You need Rust (`winget install Rustlang.Rustup`) and QEMU
(`winget install SoftwareFreedomConservancy.QEMU`). Then:

```powershell
.\run.ps1              # build, then boot full screen, shaped and sized like your display
.\run.ps1 -Windowed    # same, in a window
.\run.ps1 -Release     # an optimized build
.\run.ps1 -FreshDisk   # start over with a blank data disk
```

If PowerShell says running scripts is disabled, run
`powershell -ExecutionPolicy Bypass -File .\run.ps1` instead (that allows
this one script, this once).

Click inside QEMU and it takes over your mouse; press **Ctrl+Alt+G** to get
it back, and **Ctrl+Alt+F** to switch between full screen and a window. The
first time, the data disk is blank: type `format sata1` in the terminal to
set it up, and `help` lists every command.

[Building and running](docs/building-and-running.md) has every option, and
what QEMU and the disks are. To start a real PC from a USB stick, or put
Genesis in its boot menu next to Windows, see [Genesis on a real
PC](docs/real-hardware.md).

## Documentation

[docs/](docs/README.md) has the rest:

| Page | What it covers |
|---|---|
| [Using Genesis](docs/using-genesis.md) | Signing in, the desktop, windows, keys, Settings, the apps, Files and the terminal |
| [Browser](docs/browser.md) | Tabs, loading, downloads, cookies, style sheets, scripts, YouTube's pages, the JavaScript engine |
| [Networking](docs/networking.md) | Getting online, HTTPS, phone tethering, Wi-Fi |
| [Security](docs/security.md) | Protections, encrypted files, the firewall, Secure Boot |
| [Building and running](docs/building-and-running.md) | `run.ps1`, QEMU, the disks, a real PC |
| [Genesis on a real PC](docs/real-hardware.md) | A USB stick, dual boot, and what works on the Victus |
| [Genesis with Secure Boot on](docs/secure-boot.md) | Enrolling Genesis's key once |
| [Testing](docs/testing.md) | Tests for each crate, headless runs, test data |
| [How Genesis is built](docs/architecture.md) | The folders, the kernel, booting, memory, smooth drawing |
| [Writing an app](docs/writing-apps.md) | The `genesis` library, windows, the toolkit, threads |
| [Text and fonts](docs/text-and-fonts.md) | The Noto fonts and Genesis's text engine |
| [Video in Genesis](docs/video.md) | The decoders and the Video app, toward YouTube at 4K |
| [Video in web pages](docs/media.md) | `<video>`, `<audio>` and Media Source Extensions |
| [Roadmap](docs/roadmap.md) | The phases, from first boot to a reason to switch |
| [Known limits](docs/limits.md) | What's still missing or basic |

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
