# Security

Genesis is written in Rust, which rules out memory-safety errors, the kind
behind about 70% of Microsoft's security bugs (see [Why we can
win](../README.md#why-we-can-win)). On top of that: programs kept apart, a password that's never stored, encrypted
files, a firewall with no open ports, and Secure Boot with Genesis's own
key. [Limits](limits.md#security) lists the gaps that are known.

## Protections

Programs run in their own memory and can't reach the kernel's or each
other's; they can't open Genesis's own folder on the data drive (the
account and settings), and nothing but the lock screen and Settings can
change the account.

Passwords are stretched with 600,000 rounds of PBKDF2-SHA256 (with the
processor's SHA instructions when it has them and they pass a check at
startup), and only a check value made from that (an HMAC) is kept (older
accounts are brought up to date at the next unlock); wrong guesses make the
lock screen wait longer and longer. The password typed is wiped from memory
once checked. Started from a USB stick, the lock screen waits for the
stick's data drive to come up rather than starting unlocked. [Signing
in](using-genesis.md#signing-in) shows the lock screen from the user's side.

Drives and USB devices are checked before anything on them is trusted, so a
crafted stick can't crash Genesis or reach outside its own folders. Where
the processor has them, SMEP and UMIP are on (the boot log says).

## Encrypted files

In Settings, Account, **Encrypt my files** (with your password) seals every
file on the data drive with ChaCha20-Poly1305, and every file written
after; reading opens them again, so apps don't notice. The key is random,
kept on the drive sealed with a key made from your password, and opened
only when you sign in, so someone with the drive (or the stick) can't read
your files, and a changed file is noticed. Genesis's own folder (the account
and settings) and the boot files stay readable, so the PC can start and
show the lock screen. If you forget the password, the files can't be
opened: there's no way round it. Files' names and sizes aren't hidden.

Wi-Fi passwords and paired Bluetooth devices' keys go in Genesis's keychain
the same way: sealed with a key made from your password, opened at sign-in
(see [Networking](networking.md#the-wi-fi-panel)).

## The firewall

Genesis runs no servers, so it has no open ports: nothing on the network can
start a connection to it. Only replies to what Genesis asked for get in (a
connection it opened, the answer from the name server it asked); anything
else is dropped without a word, so to a port scan the computer isn't there.
Pings from other computers are ignored too. `firewall` in the terminal
shows what's open (each port is for one conversation Genesis started) and
what's been turned away; `firewall pings on` answers pings (saved with the
settings). Control Center has a tile for it.

A Linux program may wait for connections (a server): it's reached from
this computer itself (127.0.0.1) only, unless you open its port to other
computers with `firewall open 8080` (until `firewall close 8080`, or a
restart). A connection to a port nothing waits on is refused at once from
this computer, and from others still dropped without a word.

## Bluetooth

Bluetooth reaches everyone nearby, so nothing that comes over it is
trusted. It's off until you turn it on (then it comes on when you sign in,
until you turn it off); the PC can't be found by others'
searches; only paired devices can call it, and only while one of them isn't
connected. Every packet is read with checks on each length and count, and
the tests send broken ones at random
([How it's built](networking.md#how-bluetooth-is-built)).

A device counts for nothing until its connection is encrypted with a key
from pairing. These known attacks are guarded against:

| Attack | What it does | What Genesis does |
|---|---|---|
| Pairing by itself | A device pairs without being asked, then types | Pairing starts only from this PC, with the device you picked; any other that asks is told no |
| Listening to an old pairing | A PIN, or Low Energy's pairing before Secure Connections: the key can be worked out from what's overheard | Refuses both. (So Low Energy devices from before Bluetooth 4.2, of 2014, and some made since, don't pair) |
| Someone in between | Pairs with each side as if it were the other | A number typed on the keyboard, or compared. One that can do neither may point, not type; for a keyboard you're asked first |
| A mouse that types | Pairs as a mouse, which can't be checked, then sends key presses | What it says it is was shown when you picked it: from a mouse paired without a check, only movements and buttons count |
| Typing before it's checked | Sends key presses as soon as it's connected | Nothing but the connection's own signalling and pairing is read until it's encrypted with the right key |
| KNOB (CVE-2019-9506) | Makes the encryption key 1 byte long | Asks the controller the size on every connection, and again when keys change: 16 bytes, or it's ended. That's what BLUFFS (CVE-2023-24023) needs as well |
| BIAS (CVE-2020-10135) | Poses as a paired device by never being asked for its key, or by saying it only knows older security | Always asks for the key itself, whoever called; a device paired with P-256 has to use AES-CCM each time |
| Invalid curve (CVE-2018-5383) | Sends a public key that isn't on the curve, to find ours | Such a key ends the pairing; the key pair's a new one each time. (On classic the controller's firmware does this exchange, and the check) |
| Reflected key (CVE-2020-26558) | Sends our own public key back, to pass the passkey check without the passkey | Refuses it, and the specification's debug key, whose secret half is printed there |
| BLURtooth (CVE-2020-15802) | Pairs one way to replace a key made the other way | Makes no keys for one kind of Bluetooth from the other's |

A paired device that comes back without its key isn't paired again by
itself: it's tried later, and you can forget it and pair it anew.

What isn't guarded against: someone who shows you their number while you
pair (compare it with the right device's screen, and type it only there);
one who jams the radio; and in pairing a mouse, someone in between, who
could then move the pointer but not type.

## Secure Boot

The bootloader is signed with Genesis's own key, so with that key enrolled
once (in MokManager, through the shim Ventoy starts with), the PC starts
Genesis with Secure Boot on, and Windows stops forgetting its PIN. The
bootloader then checks the kernel and every program against a list of their
hashes signed with the same key: with Secure Boot on, a changed kernel
doesn't start, and a changed or added program is left out. See [Genesis
with Secure Boot on](secure-boot.md).

## Where it lives

- `boot/src/verify.rs`: the bootloader's check of the kernel and programs
  against their signed list.
- `tools/secureboot/`: `genesis-sign`, the signing tool (see
  [How Genesis is built](architecture.md#the-parts)).
- In the kernel ([Inside the kernel](architecture.md#inside-the-kernel)):
  `accounts.rs` (the account), `vault.rs` (encrypted files), `keychain.rs`
  (secrets kept for you), `crypto.rs` (SHA-256, HMAC and PBKDF2),
  `random.rs` (random numbers) and `gui/lock.rs` (the lock screen).
- `tls/`: the cryptography, shared with HTTPS (see
  [Networking](networking.md#https)).
