# Genesis on a real PC

Genesis has now run on a real PC, the HP Victus 15 these steps were written
for (its hardware reports are in `hardware-reports\`). These steps put it on
a real PC: first from a USB stick, which changes nothing on the PC's own
drive, then, if you like, next to Windows in the boot menu.

They're written for an HP Victus 15 (Intel Core i7-12650H), but work the same
on most PCs from the last ten years; only the keys for the firmware setup and
boot menu differ.

## What to expect

| | |
|---|---|
| Screen | Works, at the panel's resolution, through the firmware's framebuffer (no graphics acceleration yet). The GPU driver's first steps are waiting to be tried: [six commands, in order](#trying-the-graphics-commands) |
| Built-in keyboard | Should work: laptop keyboards behave like PS/2 ones |
| Touchpad | **Works** (2 Dec: the ELAN pad's touches came through, about 1,800 reports in one session). Tap to click (two fingers for a right click), two fingers to scroll, press the pad to click (on the right with two fingers, or in the bottom right corner). `touchpad` (and the hardware report) says how it went |
| USB keyboard and mouse | Should work (xHCI), plugged into the laptop or into a USB hub |
| SSD (NVMe) | Should work. Windows' EFI partition shows up read-only; Genesis only ever writes to a partition labelled GENESIS |
| Ethernet | **Works** (30 Nov: the Victus's Realtek RTL8111H got an address from the router at 100 Mb/s). Plug in a cable: Genesis gets an address by itself, and `net` shows the chip, the link speed and the address |
| Wi-Fi | **Works** (2 Dec: the AX211 joined a WPA2 network on 2.4 GHz, got an address by DHCP and carried 1,007 packets in and 765 out in its first two minutes, with none it couldn't decrypt; the build before it joined but threw away what the card decrypted). Turn it on in Control Center's Wi-Fi tile; the firmware is on the stick in `genesis\firmware`. Joining on 5 GHz (and as Wi-Fi 5 at 80 MHz) is new and not yet tried there: a network on both bands is now joined on 5 GHz when it's heard well, going back to 2.4 GHz if that fails |
| Bluetooth | **New, not yet tried there.** Keyboards and mice, over the AX211's Bluetooth (a USB device, 8087:0033, on port 10). Off until you turn it on in Control Center's Bluetooth tile; its firmware is on the stick in `genesis\firmware`. Only a simulated controller has run it so far: [Trying Bluetooth](#trying-bluetooth) says what to do, in order, and what to bring back |
| Phone tethering | **Should work, untried with a real phone** (tested with QEMU's emulated one). To get online without a cable: plug an Android phone in with a USB cable and turn on *USB tethering* (*Settings → Network & internet → Hotspot & tethering*). Genesis uses the phone's Wi-Fi or mobile data; `net` says so, and `usb` counts the frames going each way |
| Sound | **Should work now.** On the first try the sound went to the NVIDIA card's HDMI output. Genesis now prefers Intel's audio (the "Smart Sound" controller works as plain HD Audio) and the codec with the speakers: on 30 Nov it chose the Victus's Realtek ALC245, "playing through the speaker and headphones" (whether it was heard isn't in the report). The microphones need firmware Genesis doesn't load |
| Secure Boot | **Works** (30 Nov: "Secure Boot on: the bootloader, kernel and programs are all signed with Genesis's key"); see [secure-boot.md](secure-boot.md) |
| Battery, keys, power button | **Battery works** (2 Dec: its level in the top bar, through the firmware's AML). HP's firmware keeps the battery's rate to itself, so the time left now comes from the embedded controller's current, read as the firmware's own code would (not yet tried on the laptop). The brightness-down key's events reached Genesis; whether the screen dimmed, the other keys and the power button weren't checked yet Fn+F3 (brighter) came through the firmware (its `_Q11`), and Fn+F2 (dimmer) is its `_Q10`; an unknown key, E0 2B, came with them, which the report now times so it can be matched. Caps Lock's light, and the mute key's light (through the ALC245 codec, as Linux does for board 8A4F), are new and not yet tried there |
| Lid and sleep | **New, not yet tried there.** The firmware's tables say the Victus sleeps by idling (no S3; its LPS0 device is `\_SB.PEPD`, its lid `\_SB.LID0`). With *Sleep when the lid closes* on (Settings, Power; off by default), closing the lid locks the screen, turns Wi-Fi and the backlight off and idles; opening it brings them back. `standby 10` tries it for ten seconds; `battery` says how it went |
| USB stick | Genesis starts from it and reads it while running. Named GENESIS, it also keeps your account, settings and files |
| Other USB drives | Show up when plugged in, even while Genesis is running: at `/data2` if named GENESIS, otherwise read-only at `/disk2` (and so on). Sticks formatted FAT32 only, for now |

Every time it starts, Genesis saves a **hardware report** on the GENESIS
drive: the boot log, every device it found, and how each driver got on. If
you let `make-usb.ps1` name the stick GENESIS, it's on the stick: back in
Windows, open `genesis\hardware-report.txt` on it. That one file says
nearly everything about how Genesis did on this PC.

If Genesis crashes, it shows what went wrong on screen: take a photo of it
(the report can't be saved after a crash).

## Before you start

1. **Get your BitLocker recovery key** from aka.ms/myrecoverykey (or your
   Microsoft account's Devices page) and keep it somewhere other than this PC.
   Turning Secure Boot off, or changing how the PC starts, can make Windows
   ask for it at the next start.
3. Know your Windows **PIN or password**: each time Secure Boot is turned on
   or off, Windows Hello forgets the PIN and asks you to set it up again
   (see "Windows after Genesis" below).
2. Back up anything you can't lose. Nothing here touches Windows' files, but
   it's good practice whenever you change how a PC starts.

## 1. Try it from a USB stick

1. Format a USB stick as **FAT32** in File Explorer (right-click it, Format).
   This erases it. Sticks up to 32 GB can be formatted FAT32 there.
2. In this folder, run (with your stick's letter):

   ```powershell
   .\make-usb.ps1 -Drive E:
   ```

   It only accepts a USB drive formatted FAT32, shows you which drive it's
   about to write to, and asks first. Nothing on the stick is erased.
   It then offers to name the stick **GENESIS**: say yes, and Genesis keeps
   your account and files on the stick (see below).
3. Restart and press **F10** repeatedly to open the firmware setup. Under
   *Security* (or *Boot Options*), turn **Secure Boot** off. Genesis's
   bootloader isn't signed by Microsoft, so with Secure Boot on the PC
   refuses to start it. Save and exit.
4. Press **F9** repeatedly while it starts, to open the boot menu, and pick
   the USB stick (it may say "UEFI: SanDisk ..." or similar).

Windows starts as usual whenever you don't pick the stick. Leave Secure Boot
off while you're trying Genesis: turning it back on and off again each time
makes Windows forget its PIN every time (below). Better: Genesis is signed,
so Secure Boot can stay **on** once you've enrolled its key, which
[secure-boot.md](secure-boot.md) walks through.

## 2. Keep your account and files

Genesis keeps your account, settings and files on a FAT32 drive or partition
named **GENESIS**, which becomes `/data`. There are two places it can be:

- **The stick itself**, if you let `make-usb.ps1` name it GENESIS. The stick
  is then both `/boot`, where Genesis's own files are and can't be changed,
  and `/data`, for yours. Everything goes wherever the stick goes, and the PC's
  SSD isn't touched at all. Don't unplug it while Genesis is running.
- **A partition on the SSD**, which you'll want for dual boot (section 3),
  since then there's no stick. To make one, in Windows:

  1. Open **Disk Management** (right-click Start).
  2. Right-click the C: partition, **Shrink Volume**, and shrink it by 16384 MB
     (16 GB).
  3. Right-click the new *Unallocated* space, **New Simple Volume**: use all of
     it, choose **FAT32**, and type **GENESIS** as the volume label.

  Windows can read and write it too: if it has a drive letter, turn off
  Windows' *Fast Startup*, in Control Panel → Power Options → "Choose what the
  power buttons do", so Windows never leaves it half-written when you switch
  to Genesis.

With both, the drive Genesis started from comes first: starting from a
GENESIS stick, the stick is `/data` and the SSD's partition `/data2`. Each has
its own account, so you'd set one up on each.

## Sharing a pendrive with Linux (Ventoy)

[Ventoy](https://www.ventoy.net) turns a pendrive into a menu of whatever
ISO files you copy onto it: Kali, Ubuntu and so on. Genesis can sit next to
them on a small partition of its own, and appear in Ventoy's menu too.
(This setup is new and hasn't been tried on the Victus yet.)

**Installing Ventoy erases the pendrive**, Genesis and its account included.
To keep the same account, first copy `genesis\account.txt` and
`genesis\settings.txt` off it.

1. Download Ventoy for Windows from ventoy.net (or its GitHub releases page),
   extract the zip and run **Ventoy2Disk.exe**.
2. Choose the pendrive (check its size). Under **Option → Partition
   Configuration**, tick **Preserve some space at the end of the disk** and
   keep **1 GB**. Click **Install**, and confirm. (Or, from an
   administrator command prompt in Ventoy's folder, with the pendrive's
   disk number from Disk Management:
   `Ventoy2Disk.exe VTOYCLI /I /PhyDrive:2 /R:1024`.)
3. Copy ISO files onto the new **Ventoy** drive, such as Kali's *Live Boot*
   image (kali.org/get-kali) or Ubuntu Desktop (ubuntu.com). Each site lists
   a SHA256 checksum; `Get-FileHash file.iso` should match it.
4. For Genesis: in **Disk Management** (right-click Start), right-click the
   pendrive's 1 GB of *Unallocated* space, **New Simple Volume**, choose
   **FAT32**, and name it **GENESIS**. Then, with its drive letter:

   ```powershell
   .\make-usb.ps1 -Drive G:
   ```

5. Copy Genesis's bootloader onto the Ventoy drive as `genesis.efi` (from
   `target\esp\EFI\BOOT\BOOTX64.EFI`, after a build), make a folder named
   `ventoy` there, and copy `tools\ventoy\ventoy.json` and
   `tools\ventoy\ventoy_grub.cfg` into it. (Put `account.txt` and
   `settings.txt` back into `genesis\` on the GENESIS drive, if you kept
   them.)

Then press **F9** at power-on and pick the pendrive: Ventoy lists **Genesis
OS** next to the ISOs (choose *Boot in normal mode*). Started from there,
Genesis's bootloader finds the rest of Genesis on the GENESIS partition by
itself. **F6** also shows Genesis OS, another way in, and **F4** finds
Windows on the SSD. The firmware's own boot menu may list Genesis's
partition separately too.

To put a newer Genesis on it later, run `make-usb.ps1` on the GENESIS
partition's letter: it only replaces Genesis's own files there (your
account and settings stay), and the ISOs on the Ventoy partition aren't
touched. If the bootloader changed, copy it to `genesis.efi` on the
Ventoy drive again too.

## 3. Put Genesis in the boot menu (dual boot)

Once it works from the stick, you can install it next to Windows, so it
starts without the stick. In an **administrator** PowerShell, in this folder:

```powershell
.\install-dual-boot.ps1
```

It copies Genesis (about 3 MB) into the EFI system partition, in folders of
its own (`\genesis` and `\EFI\Genesis`; Windows' files aren't touched), and
adds a "Genesis OS" entry to the boot menu with `bcdedit`. Windows stays the
default: press **F9** at power-on and choose *Genesis OS* to start Genesis.
Run it again after building a new version to update it.

## Taking it out again

```powershell
.\install-dual-boot.ps1 -Uninstall
```

removes Genesis's folders and its boot entry. The GENESIS partition can be
deleted in Disk Management and C: extended back over the space. Turn Secure
Boot back on in the firmware setup if you like.

## Windows after Genesis

Genesis never changes Windows, its drive, its clock or the firmware's
settings: it only reads the PC's clock, and mounts Windows' EFI partition
read-only. Three things can still look odd back in Windows:

- **Windows asks you to set up your PIN again.** Windows Hello ties the PIN
  to the PC's security chip (TPM), and forgets it whenever Secure Boot is
  turned on or off. Pick one setting and leave it, and it stops asking:
  on, with Genesis's key enrolled ([secure-boot.md](secure-boot.md)), or
  off. Changing it can also bring up the BitLocker recovery screen once.
- **Windows' clock is 5 hours 30 minutes behind** (in India; elsewhere, your
  time zone's difference from UTC). That's Linux: Ubuntu and Kali, started
  from a Ventoy stick, set the PC's clock to UTC, while Windows (and
  Genesis) read it as local time. Windows puts it right once it syncs
  (Settings, Time & language, Date & time, *Sync now*).
- **A drive letter moved** (D: became G:, say). With a Ventoy stick plugged
  in while Windows starts, its little VTOYEFI partition can take a letter
  first. Unplug the stick and restart, or set the letters back in Disk
  Management.

## When something doesn't work

First, the hardware report (above): `genesis\hardware-report.txt` on the
GENESIS drive. Typing `report` saves it again with whatever has happened
since. In Genesis's terminal, too:

- `disks` lists the drives and partitions it found,
- `usb` lists what's plugged into each USB port (and each hub's ports, as
  "9.2" for port 2 of a hub on port 9), and why anything isn't used,
- `lspci` lists all the hardware (send it to whoever is helping, along with a
  photo of anything on screen),
- `net` shows the network card, if any (or the phone, when tethering),
- `wifi` names the Wi-Fi card, and checks the firmware on the stick fits it;
  `wifi start` tries starting the card with that firmware (see below),
- `touchpad` says how the touchpad was looked for, step by step, and what it
  answered (a photo of this is the most useful thing if it doesn't work),
- `power` says where the power goes (the battery's watts, the processor's
  watts and idle states, which devices are awake); `power 60` over a minute,
- `gpu` says what it read from the Intel graphics chip (see below).

### Trying the graphics commands

The driver for the laptop's Intel graphics is tested against a simulated
chip; it hasn't met a real one yet (QEMU has none). Nothing touches the
chip at boot, only these commands, and nothing they do outlasts a restart.
[Every register each one writes](gpu-registers.md) is listed; none of the
display's power, clocks or resolution is among them.

Do them **in this order, and stop at the first that goes wrong**: each
relies on what the one before showed. Save your work first, stay on the
laptop's own screen (no external one plugged in), and type `report` after
each, so what it said is on the stick even if the next one hangs.

| | Type | What it does | What should appear |
|---|---|---|---|
| 1 | `gpu` | Only reads, for about two seconds, after waking the chip; and asks the processor's power controller how long memory takes to answer | `Forcewake: woke ...`, 64 EUs (on the i7-12650H), how much it slept (RC6), what the display allows (watermarks, PSR), and the screen on pipe A's plane 1, at the address Genesis draws at. The screen doesn't change |
| 2 | `gpu blit` | The blitter fills a small picture in memory | `The blitter works.` The screen doesn't change |
| 3 | `gpu render` | The render engine and the blitter each run a small job, then one that never ends, are reset, and run the small one again | `Both engines work, and come back from work that never ends.` The screen doesn't change |
| 4 | `gpu flip` | Shows 120 pictures through the GPU, then goes back | A white line goes down the screen once, smoothly, in a second or two (120 pictures at the panel's speed); then `Page flips work.` and how many times the processor was interrupted (about 240; 0 means it managed without) |
| 5 | `gpu screen on` | The desktop shown by the GPU, for 15 seconds | Everything looks as before. Move windows about: nothing tears or flickers. After 15 seconds it goes back by itself |
| 6 | `gpu screen on`, then `gpu screen keep` | The same, till `gpu screen off` | The same, for as long as you like; `gpu screen` says how long copies and flips take. Then `gpu screen off` |

If something else happens:

- **It says it failed.** The desktop should go on as before, drawn by the
  processor. Type `report`, and don't go on to the next command. If it says to
  restart the computer, do that before trying again.
- **The picture is wrong, or black, in 4 or 5.** Wait: 4 goes back by
  itself after a second or two, and 5 after 15. Then `report`.
- **It says "Not touching the screen", with a reason.** The firmware set
  the display up in a way the driver doesn't take on. That's worth a
  `report`; 1 to 3 are still good.
- **The laptop stops responding.** Give it half a minute, then hold the
  power button till it's off, and start it again: the graphics chip
  starts afresh. Say which command it was, as the report can't.

Bring back `genesis\hardware-report.txt`: its "Graphics (the GPU)" section
has what each command found last.

### Trying `wifi start`

`wifi start` is the first step of a Wi-Fi driver, and hasn't met a real
card yet (QEMU has none). On the AX211 it:

1. takes over the card and resets it,
2. starts its clock,
3. puts the firmware, its loader and the rings the card talks through in
   memory,
4. starts the card, which loads the firmware from there itself,
5. waits for the firmware to say it's running, and reads what it says
   (its versions and which radio module the laptop has),
6. gives it its radio settings, and waits for it to take them,
7. stops the card again and switches off its access to memory.

It writes down each step, with the card's registers if one fails, and
saves the hardware report. Run it, then bring back
`genesis\hardware-report.txt`: its Wi-Fi section has all of it. It
doesn't connect to anything yet: scanning, joining and WPA2 come later.
If the laptop stops responding, hold the power button. Nothing is
written to the stick while it runs, and Windows isn't touched.

### Trying Wi-Fi's interrupts

The card interrupts by MSI once it's running, but Genesis only trusts that
after 20 lots of frames have each come with an interrupt (see
[Networking](networking.md#interrupts)). None of it has run on the AX211
yet. With Wi-Fi joined to a network:

1. `wifi`: just after "Wi-Fi: in ..." it should say "Interrupts: by
   message (MSI), on trial: N of 20" (or "proved" already), and its log
   "Interrupts: by message (MSI, vector 38)". "none (...)" or "given up
   on" says why not.
2. Open a web page or two, then `wifi` again: "proved", and in the log
   "Interrupts proved themselves". Pages should load as quickly as before.
3. Leave it alone for a minute, then `wakeups 10`: the Wi-Fi thread should
   turn about 10 to 30 times a second (it was about 100 before: an
   estimate, depending on what the router sends), and Wi-Fi still works
   after (open a page).
4. `standby 10`, then `wifi`: on trial again from 0 (sleep turns Wi-Fi off
   and on), proving itself again with traffic.
5. Leave the network and join it again (the Wi-Fi panel): it should still
   say "proved".

If it ever says "given up on", Wi-Fi goes on working as before (looked at
by the clock): bring back `genesis\hardware-report.txt` (its Wi-Fi section)
and say what you were doing then.

### Trying Bluetooth

Genesis's Bluetooth has only met a simulated controller, so each step here
is a first. They're in the order they build on each other: if one fails,
stop there and go to "Bring back". You need a Bluetooth keyboard and a
mouse (either is a good start), with charged batteries. Many remember only
one PC, or one for each of a few numbered buttons: pairing with Genesis
makes them forget that one, so use a free button if there is one, or expect
to pair it with Windows again afterwards.

**Turning it on**

1. Sign in, open the terminal and type `usb`. *Expect* a line with
   "Bluetooth (8087:0033)". Then type `bluetooth`. *Expect* "It's off".
2. Press **Win+A** and click the **Bluetooth** tile, then the switch.
   *Expect* "Turning on…", for up to half a minute, then "Around you".
3. Close the panel (Esc) and type `bluetooth`. *Expect* "It's on", and under it steps 1 to 6 (the
   firmware's name, `ibt-0040-0041.sfi` or another, is in them) and a line
   that starts "Set up: Bluetooth 5". If it says a file isn't there, that
   name is what's needed: write it down.
4. Turn the switch off and on again. *Expect* it to come back sooner (the
   firmware is still loaded).

**Finding**

5. Put the mouse or keyboard in pairing mode (usually its Bluetooth button,
   held until a light blinks fast), and click **Find**. *Expect* it in the
   list by its name within ten seconds or so. `bluetooth find` in the
   terminal lists everything it heard, with each one's signal.

**A mouse**

6. Click the mouse in the panel. *Expect* no question (a mouse can only
   move things, whoever's it is), the island to say "Paired", and the mouse
   under "Your devices", connected, within a few seconds.
7. Move it, click, right-click and scroll. *Expect* it to act like the
   USB one, smoothly.

**A keyboard**

8. Click the keyboard. *Expect* six digits: type them on it, then Enter.
   Each should light up as it's typed. *Expect* "Paired". (If it says "It
   can't be checked" instead, the keyboard takes no number: say so, and
   click **Pair anyway** if it's certainly yours.)
9. Type in the terminal with it: letters, Shift, Ctrl+C, the arrows, a key
   held down (it repeats), Caps Lock. Its Caps Lock light isn't expected to
   work yet.
10. Use both at once for a minute, with Wi-Fi on and something downloading.
    *Expect* no lost or stuck keys.

**Coming back**

11. Turn the keyboard off and on (its switch), then type. *Expect* it back
    within a few seconds.
12. Restart Genesis and sign in (with the laptop's own keyboard). *Expect*
    Bluetooth to come on by itself, and both devices to come back when
    they're used.
13. `standby 10`. *Expect* Bluetooth off while it sleeps, then on, and the
    devices back.

**Forgetting**

14. Click the mouse under "Your devices", then **Forget**. *Expect* it gone,
    and not coming back when it's moved. Then forget the keyboard too, or
    keep it.

**Bring back**

Type `report` before turning Bluetooth off (its lines start afresh each
time it's turned on), and bring back `genesis\hardware-report.txt`: its
Bluetooth section has the steps, and why anything failed. Say which step
was the last that worked, and what the screen said (a photo is best, though
the panel shows the names of the devices around you; the report has no
names, no addresses and nothing that was typed). If the laptop stops
responding, hold the power button. Nothing here writes to Windows' drive,
and the controller loses the firmware when it loses power.

### Trying the battery savings

None of this has run on the laptop yet, and every number below is an
estimate until it has: `power` measures, and the point of this test is
to replace the estimates with what it says. Under Windows, `nvidia-smi`
showed the NVIDIA chip drawing about 12.5 W idle with no screen on it.
Do it on battery, with the lid open, Wi-Fi joined, the brightness at
about half, and nothing else running; let it sit for two minutes first.

1. `power 60`. Write down the battery line (watts, time left), the
   package's power and its idle states (PC2 to PC10), each processor's
   core idle states (C1, C6, C7: an idle core should be mostly in C7, and
   the package then reaches PC8 or PC10), and the devices:
   the NVIDIA chip (01:00.0) should say D0, and the NVMe drive whether it
   takes APST ("as deep as PS4, after 2000 ms", say).
2. `power gpu off`. It should say "powered off (D3cold)" with each step
   (01:00.1 and 01:00.0 D3hot, the chip's and the port's `_PS3`, the
   power resource's `_OFF`). If the laptop stops responding, hold the
   power button: nothing was saved anywhere, and the next start is as
   before. Then `power 60` again: expect a few watts less (perhaps 3 to
   10, depending on what the chip drew without a driver), and 01:00.0
   reading as not there. `power gpu on` should say "on again", and
   01:00.0 should answer (D0) in `power`.
3. `wifi`: its log should say "Power saving: on battery, it dozes between
   beacons when idle". Open a web page to check Wi-Fi still works. Plug
   the charger in: within a few seconds (when the battery's next read)
   "on the charger, it stays awake".
4. Unplug again. `power` should say "energy-performance bias 8 of 15"
   on battery, and "as the firmware left it" on the charger.
5. Settings, Power, Battery saver: Always. The island should say
   "Battery saver on"; `power` should add "at most 2.x GHz (no turbo)"
   and "bias 15 of 15". Leave it alone: after 30 seconds the screen dims,
   after two minutes it goes dark; a key brings it back. Then `power 60`
   once more, and set the saver back to "Below 20%".
6. If all that went well: Settings, Power, "Turn the second graphics chip
   off", then restart: 30 seconds after starting it should turn the chip
   off by itself (the report's Power section says so).

Bring back `genesis\hardware-report.txt` (its Power and Wi-Fi sections)
and a photo of each `power 60`. The first step's numbers alone are worth
having: nobody has measured what Genesis draws yet.

### Trying the graphics chip's sleep

The processor's package only reaches its deep idle states (PC8, PC10)
while the graphics chip sleeps as well (RC6). Nobody has looked yet
whether the Victus's firmware leaves that on. `gpu sleep on` turns it on,
as Linux does, but it has only met the simulated chip so far: it stays off
until it's typed, and after every restart. Do it after `gpu` (step 1 of
[Trying the graphics commands](#trying-the-graphics-commands)) went well,
on battery as above, with your work saved, and type `report` after each
step.

1. `gpu`. The line "The GT slept (RC6) ...% of 1.0 s" says how much it
   sleeps as the firmware left it, and the one after how that's set. If
   it's nearly 100% already, the firmware left it on: the rest is still
   worth doing, but won't save much. Its last lines ("Watermarks ...",
   "So the firmware allows this ...", "The panel refreshing itself ...")
   say what the display allows meanwhile, which decides what's worth
   writing next: nothing of it is changed.
2. `power 60`: the package's watts and its states, and the "Intel
   graphics" line, as they are now.
3. `gpu sleep on`. After about a third of a second it should say "Told to
   sleep, the GT slept 19x of 200 ms", "It woke in N us when asked, and
   still knew what it was set to", "Let go, it slept 9x of 100 ms by
   itself", and "It sleeps between jobs from now on". The screen doesn't
   change. If something isn't right it says what, and puts the firmware's
   settings back by itself.
4. `power 60` again: "Intel graphics" should now say nearly 100%, and the
   package's watts and states are what this is about.
5. If `gpu render` worked before: `gpu render`, which should say the same as
   then, now with the chip asleep between its jobs. If `gpu screen on` did,
   that too: everything looks as before, and after its 15 seconds
   `gpu sleep` should still say it sleeps.
6. `gpu sleep off`: "It's as the firmware left it".

If it says to restart the computer, do that before trying anything else.
If the laptop stops responding, hold the power button till it's off:
nothing was saved, and the next start is as before. Say which step it was.
