# Genesis with Secure Boot on

Until now, starting Genesis meant turning Secure Boot off in the firmware
setup, and every time Secure Boot is turned on or off, Windows forgets its
PIN (see [real-hardware.md](real-hardware.md#windows-after-genesis)).
Genesis is now signed, so Secure Boot can stay **on** for good: Windows,
Ventoy's Linux systems and Genesis all start with it.

## How it fits together

1. The firmware trusts programs signed by Microsoft. One of those is
   **shim**, a small loader Linux distributions publish; Ventoy's stick
   starts with one (`EFI\BOOT\BOOTX64.EFI` on its little VTOYEFI part).
2. Shim also trusts any key you enroll in its list, the **MOK** list
   (Machine Owner Keys), from its blue **MokManager** screen. You enroll two:
   Ventoy's (its menu is signed with it) and Genesis's.
3. Genesis's bootloader is signed with Genesis's key, so shim lets Ventoy
   start it.
4. The bootloader checks the kernel and every program against a list of
   their SHA-256 hashes, signed with the same key (`genesis\manifest.txt`
   and `.sig`). With Secure Boot on, a changed kernel stops the start, and a
   changed or added program is left out. Programs then run from the copies
   the bootloader checked, never read again from the drive (which could
   change after the check). So from the firmware to the last program,
   everything that runs is checked.

The boot log says how it went, and so does Task Manager's System page:
"Secure Boot on: the bootloader, kernel and programs are all signed with
Genesis's key".

## The key

`tools\secureboot\make-key.ps1` made it, once, on the PC Genesis is built
on:

- The **private key** is in `%USERPROFILE%\.genesis\secure-boot`, outside
  the project. Whoever has it can sign programs your PC will then trust, so
  never share it; keep a copy somewhere safe (if it's lost, make a new one
  and enroll that).
- The **certificate**, its public half, is `secureboot\genesis-secure-boot.cer`.
  The bootloader is built to check against it, and it's what you enroll.

`.\run.ps1` signs every build when the key is there (with
`tools\secureboot`, Genesis's own signing tool), and puts the certificate at
the top of the boot drive as `genesis-secure-boot.cer`.

## Turning it on (once)

First, the stick needs this build (from this PC), with
`genesis-secure-boot.cer` at the top of its GENESIS part.

1. Restart, press **F10** for the firmware setup, and under *Security* (or
   *Boot Options*) turn **Secure Boot on**. Save and exit.
2. Press **F9** for the boot menu and pick the USB stick.
3. A blue screen, **Shim UEFI key management** (MokManager), appears: Ventoy
   isn't trusted yet. Press a key within 10 seconds.
4. Choose **Enroll key from disk**, pick the small **VTOYEFI** volume, then
   `ENROLL_THIS_KEY_IN_MOKMANAGER.cer`. Choose **Continue**, then **Yes**.
5. Choose **Enroll key from disk** again, pick the **GENESIS** volume, then
   `genesis-secure-boot.cer`. **Continue**, **Yes**.
6. Choose **Reboot**, press **F9** again, pick the stick, and choose Genesis
   in Ventoy's menu.

Windows forgets its PIN one last time (Secure Boot changed); set it up
again, and it stays as long as Secure Boot stays on. It may also ask once
for the BitLocker recovery key.

## If it doesn't start

- **"Verification failed" or "Security Violation" from Ventoy or shim:** the
  key wasn't enrolled; at the next start MokManager offers it again (or
  turn Secure Boot off, which is how things were before).
- **The Genesis bootloader says a file isn't signed or doesn't match:**
  the stick has files from a build that wasn't signed, or was changed since.
  Copy the latest build to it again.
- Turning Secure Boot off always gets you back to where you were; the
  enrolled keys stay, harmlessly, for next time.
