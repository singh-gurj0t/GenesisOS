# Building and running Genesis

`run.ps1` builds Genesis and starts it in QEMU, a virtual PC, on Windows.
The same build goes on a USB stick to start a real PC.

- [What you need](#what-you-need)
- [run.ps1](#runps1)
- [The screen](#the-screen)
- [QEMU, the pretend PC](#qemu-the-pretend-pc)
- [The disks](#the-disks)
- [On a real PC](#on-a-real-pc)
- [Trying a real PC's situations in QEMU](#trying-a-real-pcs-situations-in-qemu)

## What you need

You need Rust (`winget install Rustlang.Rustup`) and QEMU
(`winget install SoftwareFreedomConservancy.QEMU`).

If PowerShell says running scripts is disabled, run
`powershell -ExecutionPolicy Bypass -File .\run.ps1` instead (that allows
this one script, this once).

If the project path is longer than 100 characters, the build folder is
`%LOCALAPPDATA%\genesis-os\target` instead of `target\`, because Windows build
tools fail on very long paths.

## run.ps1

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

[Testing](testing.md#headless-runs) says more about `-Headless` and the
steps `-Type` takes. More options make the virtual PC look like a laptop:
see [below](#trying-a-real-pcs-situations-in-qemu).

## The screen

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

## QEMU, the pretend PC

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

Click inside QEMU and it takes over your mouse; press **Ctrl+Alt+G** to get
it back.

QEMU emulates a PC with 4 cores; change `-smp 4` in `run.ps1` for more or fewer.

![Four cores at work](multicore.png)

## The disks

The virtual PC has two disks. The boot drive (`/boot`) is read-only. The
data disk (`/data`) is a 128 MiB file, `target\data.img`, that keeps its
contents between runs. The first time, it's blank: type `format sata1` to
set it up. Headless runs use a data disk of their own (see
[Testing](testing.md#headless-runs)).

## On a real PC

**[Genesis on a real PC](real-hardware.md)** has the steps, and what
to expect. In short:

```powershell
.\make-usb.ps1 -Drive E:        # put Genesis on a FAT32 USB stick (asks first; erases nothing)
.\install-dual-boot.ps1         # later, as administrator: add Genesis to this PC's boot menu, next to Windows
.\install-dual-boot.ps1 -Uninstall
```

Genesis is signed, so Secure Boot can stay on once its key is enrolled
([Genesis with Secure Boot on](secure-boot.md)); or turn Secure Boot off in
the PC's firmware setup. Either way, have your BitLocker recovery key to
hand.

On a real PC Genesis keeps your account and files on a FAT32 drive or
partition named **GENESIS**: the stick itself, if `make-usb.ps1` names it
that (it offers), or a partition on the SSD. Every other drive it finds
(such as Windows' EFI partition) it only reads. USB drives show up when
they're plugged in, and go when they're taken out.

It has run on one real PC so far, an HP Victus 15: Secure Boot, the screen,
keyboard, USB, NVMe, Ethernet, sound and the touchpad all came up (Wi-Fi
starts and scans there; joining a network hasn't been tried there yet).

## Trying a real PC's situations in QEMU

To try the same situations in QEMU first:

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
