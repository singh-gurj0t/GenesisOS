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

Wi-Fi passwords go in Genesis's keychain the same way: sealed with a key
made from your password, opened at sign-in (see
[Networking](networking.md#the-wi-fi-panel)).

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
