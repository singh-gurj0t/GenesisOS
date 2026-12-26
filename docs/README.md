# Genesis documentation

How to use Genesis, build it, test it and change it. The [README](../README.md)
on the front page is the short version.

## Using it

- [Using Genesis](using-genesis.md): starting and signing in, the desktop,
  windows, keys, Task Manager, Settings, the apps, Files and the terminal.
- [Browser](browser.md): tabs, loading and the cache, downloads,
  bookmarks, cookies, style sheets, pages' scripts and WebSockets,
  YouTube's pages, and the JavaScript engine.
- [Networking](networking.md): getting online, HTTPS, a phone's USB
  tethering, and Wi-Fi.
- [Security](security.md): what keeps programs apart, the password,
  encrypted files, the firewall and Secure Boot.

## Building and running it

- [Building and running](building-and-running.md): `run.ps1` and its
  options, QEMU, the disks, and putting Genesis on a real PC.
- [Genesis on a real PC](real-hardware.md): a USB stick, keeping your
  files, dual boot, and what works on the HP Victus 15.
- [What Genesis writes on the graphics chip](gpu-registers.md): every
  register, by command.
- [Genesis with Secure Boot on](secure-boot.md): enrolling Genesis's key
  once, so Secure Boot can stay on.
- [Testing](testing.md): tests on the build machine for each crate,
  headless runs in QEMU, and where the test data comes from.

## Inside it

- [How Genesis is built](architecture.md): the folders, inside the kernel,
  how it boots, memory layout, system calls and smooth drawing.
- [Writing an app](writing-apps.md): the `genesis` library, windows, the
  app toolkit, threads and SIMD.
- [Text and fonts](text-and-fonts.md): the Noto fonts and Genesis's own
  text engine.
- [Video in Genesis](video.md): the VP9, AV1 and Opus decoders and the
  Video app, stage by stage, toward YouTube at 4K.
- [Video in web pages](media.md): `<video>`, `<audio>` and Media Source
  Extensions, for Browser.

## Where it's going

- [Roadmap](roadmap.md): the phases, from first boot to a reason to switch.
- [Known limits](limits.md): what's still missing or basic, by area.
