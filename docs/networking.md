# Networking

Genesis has its own TCP/IP and its own TLS, and gets online through a
network cable, a phone's USB tethering, or (new, on Intel's AX211) Wi-Fi.
Bluetooth, on the same card, is for keyboards and mice so far
([Bluetooth](#bluetooth)).
[Limits](limits.md#networking-and-tls) says what's basic about it so far,
and [the firewall](security.md#the-firewall) what it lets in.

## Getting online

Genesis gets an address from the network by itself (DHCP). In the
terminal, `net` shows the connection, `ping 10.0.2.2` checks the router
answers, `dns example.com` looks a name up, and `fetch https://example.com`
downloads a web page. `fetch https://example.com/cat.jpg cat.jpg` saves
what it downloads.

The network cards it has drivers for are Intel's e1000 (the one QEMU's
virtual PC has, behind QEMU's built-in router: see [Building and
running](building-and-running.md#qemu-the-pretend-pc)) and Realtek's
RTL8111/8168 (the wired network in many laptops). The TCP/IP itself is in
the kernel's `net/` ([Inside the kernel](architecture.md#inside-the-kernel)).

## HTTPS

HTTPS is Genesis's own TLS: 1.3, or 1.2 for sites that haven't moved on
(`fetch` says which). It checks the site's certificates up to a trusted
root, so a site that isn't who it says is refused.

It's in `tls/`: TLS 1.3 and 1.2 and their cryptography, all our own: SHA-2,
HMAC, HKDF and the TLS 1.2 PRF, PBKDF2 (for Genesis's passwords, with the
processor's SHA instructions where it has them), AES-GCM,
ChaCha20-Poly1305, key exchange on X25519, P-256 and P-384, RSA and ECDSA
(P-256, P-384) signature checks, X.509 certificates and chains, and the
trusted roots (`tls/roots`, exported by `tools/export-roots.ps1`).
[Testing](testing.md#tests-on-the-build-machine) says how it's checked.

## Phone tethering

To get online without a cable, Genesis can use a phone's connection (its
Wi-Fi or mobile data), through the phone's USB tethering. Plug the phone in with a USB cable, and turn on **USB tethering** (Android:
*Settings → Network & internet → Hotspot & tethering → USB tethering*).
Genesis finds it within a second or two, says *"Phone sharing its
connection (USB, RNDIS) connected"*, and gets an address from it; `net`
then says *Link: through the phone's Wi-Fi or mobile data*. Android phones
speak RNDIS; phones and USB network adapters that speak CDC Ethernet work
too. With a network cable in as well, the cable is used and the phone kept
in reserve: unplug the cable and Genesis switches to the phone by itself.
(iPhones use a protocol of Apple's own, which Genesis doesn't speak yet.)

`.\run.ps1 -Tether` tries this in QEMU: no network card, online through a
USB network device instead.

## Wi-Fi

### The Wi-Fi panel

On PCs with an AX211, Control Center's network tile is Wi-Fi: it turns
Wi-Fi on and opens the Wi-Fi panel: a switch, the network Wi-Fi is in, and
the networks around (strongest first, each with its signal and a lock if it
has a password), and Scan. Click one and it opens in place: what it is, the
password (8 to 63 characters, shown as dots and wiped from memory once
used) and Connect; the network Wi-Fi is in opens to Disconnect. A
network with routers on both bands is joined on 5 GHz when that's heard
well (-70 dBm or better), as Wi-Fi 5 at 80 MHz where the router and the
country's rules allow; if that fails, or gives no address within 30
seconds, Wi-Fi goes to its 2.4 GHz router instead. Joining
says how it went in the island. Networks joined are remembered (**Saved**):
their passwords go in Genesis's keychain, sealed with a key made from your
password, and after a scan Wi-Fi joins the strongest one it knows by
itself. At sign-in it turns itself on to do that, unless you last turned it
off. A saved network opens to Connect (no password) and **Forget**.

### The `wifi` command

`wifi` says which Wi-Fi card the PC has, which firmware file it would run,
whether that's on the boot drive, and what it and its radio settings hold.
On an AX211, `wifi start` (or a click on Control Center's Wi-Fi tile)
starts the card with its firmware and radio settings, sets the firmware up
as a station, scans the 2.4 and 5 GHz channels the country's rules allow
(probing where they let it, listening elsewhere), lists the networks it
heard (name, channel, security, Wi-Fi 4 or 5 and how wide, signal), writes
down each step (in the hardware report too, with the rules: which channels
are allowed, need radar detection or are listened on only), and stops the
card again. [Genesis on a real
PC](real-hardware.md#trying-wifi-start) has more on trying it.

### Power saving

The card's own power saving is always on (it powers down what it isn't
using), as iwlwifi has it. In a network, on battery, it also dozes between
the router's beacons once nothing's been sent or received for 100 ms
(iwlwifi's "balanced" default, without skipping beacons or U-APSD); on the
charger it stays awake, for the quickest answers. It changes as the charger
comes and goes, and the Wi-Fi log says so.

### Interrupts

Once it's running, the card interrupts by a message (MSI), the plain way
iwlwifi has when it doesn't use MSI-X: for the causes iwlwifi has it
interrupt for, its interrupts off as soon as one comes, and on again once
Wi-Fi's thread has acknowledged them and taken what the card wrote (with
iwlwifi's one-shot periodic interrupt 8 ms after frames, for any it hadn't
yet said were written). The thread doesn't trust them at first: it goes on
looking at the card by the clock (10 ms apart when a network's quiet) until
20 lots of frames in a row have each come with an interrupt. Then, when
it's quiet, it waits for one, looking only every 100 ms. If a look ever
finds frames that no interrupt announced (within 10 ms), it gives them up
until Genesis restarts, and looks by the clock as before. Stopping the card
(Wi-Fi off, sleep) switches its interrupts off; starting it sets them up
again, on trial; leaving a network sets them up again too. `wifi` says how
they're going: on trial (how many of the 20), proved, or given up on and why.

### How it's built

- **`wifi/`** is Wi-Fi's hardware-free half: which Intel Wi-Fi card a PC
  has (from its PCI ID and its own registers), which firmware file that
  chip runs, reading such a file and its radio settings (`.pnvm`), the
  memory layouts for starting an AX210-family card, commands to its
  firmware and what it sends back (`transport`), setting it up and scanning
  (`setup`, `scan`), the country's rules the firmware gives: which channels
  may be used, probed on, and how wide (`regulatory`), sending frames and
  rate control (`tx`), joining a network and what the firmware is told
  along the way (`join`, `station`), 802.11 frames, with HT and VHT
  (`ieee80211`), and WPA2-Personal: SHA-1, the passphrase into keys, AES
  key wrap and the 4-way handshake (`sha1`, `wpa`).
- **The kernel's `wifi/`** runs the card on a thread of its own (see
  [Inside the kernel](architecture.md#inside-the-kernel)).
- **`firmware/`** is for Intel's Wi-Fi firmware for the AX211, from
  linux-firmware ([`firmware/README.md`](../firmware/README.md) says where
  from, its hashes and its licence). The build copies it to
  `genesis\firmware`.

The passwords for saved networks are kept by the kernel's keychain
(`keychain.rs`); [Security](security.md) says how Genesis keeps secrets.

## Bluetooth

Bluetooth keyboards and mice, classic and Low Energy ones, can be paired
and used. On the HP Victus it's the AX211's, a USB device of Intel's
(8087:0033) on the laptop's internal port 10. `usb` lists it, and
`bluetooth` names it and says what it's doing. Turning it on, in the panel
or with `bluetooth start`, goes through these steps, each of which it says
(in the hardware report too):

1. asks it what it is: Intel's controllers answer with records naming
   their chip and radio, which give the firmware file it needs
   (`ibt-0040-0041.sfi` and `.ddc` are expected on the AX211);
2. sends it that firmware from `genesis\firmware` (Intel's signed headers,
   then its commands, a fragment at a time), and waits for it to say it
   checked and took it;
3. starts the firmware (an Intel Reset at the address the file gives),
   and waits for it to say it's up;
4. gives it its device configuration (the `.ddc` file);
5. reads its Bluetooth version and its address;
6. resets it and sets it up: what it can do, which events to send, who
   this PC is ("Genesis", a laptop). The PC is never discoverable.

It hasn't met the real controller yet. Its firmware files are
linux-firmware's ([`firmware/README.md`](../firmware/README.md) says where
from, and their hashes); sending the firmware takes about 2,900 commands,
some 15 seconds over USB.

`bluetooth find` looks for devices for about ten seconds: a classic
inquiry and a Low Energy scan at once, then the names of classic devices
that didn't say theirs. Each has a name (cleaned: it's whatever the device
says), a kind (from its class or appearance) and a signal. The scan asks
from an address made up for it, so it doesn't give the PC's own away.

`bluetooth pair NAME` pairs with one of them: it says the number to type on
the device, or to compare with the one it shows (`bluetooth yes` or `no`).
The key's kept in the keychain, and from then on the device comes back by
itself: Genesis listens for paired Low Energy devices, and lets paired
classic ones call. What's typed goes where USB keyboards' keys go, and
movements where USB mice's do. `bluetooth forget NAME` forgets one.
[Security](security.md#bluetooth) says what's refused, and why.

`bluetooth simulate` runs all of this on a simulated controller with
simulated devices, for QEMU, which has no Bluetooth: there, `bluetooth type
TEXT` types on its keyboard once one's paired, `bluetooth type` alone has
the pairing number typed once one's asked for (`bluetooth type 1`, a wrong
one), and `bluetooth move X Y` moves its mouse.

### The Bluetooth panel

On PCs with Bluetooth, Control Center has a tile for it, which says the
device that's connected (or how many are), and opens the panel:

- **The switch.** Bluetooth is off until you turn it on. After that it
  comes on when you sign in, until you turn it off again. It goes off
  while the PC sleeps.
- **Your devices**, the paired ones, with which are connected. Click one to
  forget it.
- **Around you**: the keyboards and mice near you. It looks for ten seconds
  as the panel opens, and again with Find. Devices Genesis can't use yet
  (headphones, phones) are only counted.

Click a keyboard or mouse to pair it. A keyboard is given a number to type
on it, whose digits light up as they're typed; one with a screen shows a
number to compare; for one that can do neither, the panel says that nobody
can tell whether it's the right one, and asks whether to pair it anyway. A
mouse is paired without asking: it can only point, as nothing it types
counts. Closing the panel ends a pairing that's halfway.

![The Bluetooth panel pairing a keyboard: the number to type on it, four of its six digits typed](bluetooth-panel.png)

### The plan

Each stage needs the laptop to try it on, so each is a part of its own.

1. **The controller started** (written): found on USB, its firmware
   loaded, its version read.
2. **Finding devices** (written): the controller reset and set up (its event mask,
   its name), then scanning: classic inquiry and Bluetooth Low Energy
   advertisements, listing what's around (name, kind, signal).
3. **Connections and L2CAP** (written): ACL links, and L2CAP's channels
   over them (its signalling, and putting packets back together).
4. **Pairing** (written): classic Secure Simple Pairing and LE Secure
   Connections (both ECDH on P-256, which `tls/` has), with the keys kept
   in the keychain, so paired devices come back by themselves.
5. **Keyboards and mice** (written): HID over L2CAP (classic) and HID
   over GATT (LE: ATT and GATT first), into the same paths USB keyboards
   and mice use.
6. **Headphones**: A2DP (AVDTP over L2CAP, with an SBC encoder) from the
   sound mixer; later the headset profile for microphones, and LE Audio.
7. **The Bluetooth panel** (written): on and off in Control Center,
   devices around, pairing, and the paired ones.

Wi-Fi and Bluetooth share the AX211's antennas; their firmwares arrange
that between them (Wi-Fi's is told Bluetooth is there, `BT_CONFIG`).

### How Bluetooth is built

- **`bluetooth/`** is Bluetooth's hardware-free half: HCI commands and
  events, and putting them back together from USB's pieces (`hci`); how
  Intel's controllers are started: their version records, the firmware
  file's name and how it's sent, the reset into it, and the device
  configuration (`intel`, from Linux's `btintel.c`); what devices say
  about themselves (`devices`); one connection's channels (`l2cap`); and
  everything above the controller as one state machine that does no I/O
  (`host`).
- **`bluetooth/src/sim.rs`** is a simulated controller, written from the
  specification rather than from `host`: it checks each command's length
  and values, that it comes when it's allowed, and notes what isn't. Its
  devices have their own side of L2CAP, pairing, service discovery and
  attributes, which check what they're sent too.
- **Connections** (`host/links.rs`, `l2cap.rs`): one is made at a time,
  seven at most, and only by this PC. The controller has room for so many
  data packets of so many bytes, and says when some are sent; no more are
  given to it. Data can come before the news that its connection is made
  (USB brings them on different endpoints): a few packets wait for that.
  A device can have up to eight channels, up to 1024 bytes a packet
  (600 on Low Energy), and only so many answers waiting; asking to open
  one before it's paired gets "security block".
- **Pairing** (`host/pairing.rs`): on classic the controllers do the
  exchange and the host answers their questions; on Low Energy the host
  does it (`smp.rs`), with the key functions in `crypto.rs` (AES-CMAC and
  what's made of it, checked against the specification's sample data).
  What's kept of a paired device is a `Bond` (`bond.rs`): its address, its
  key, whether a number was checked, for one that changes its address the
  key those are made with, and what it sends (so it's asked only once).
- **Keyboards and mice** (`host/hid.rs`): once a new device's connection is
  secure, it's asked for its report descriptor: on classic with service
  discovery (`sdp.rs`), then HID's two channels are opened; on Low Energy
  by looking through its attributes (`gatt.rs`), then asking for each
  report to be sent. A classic one that comes back opens the channels
  itself, which waits until it's shown it has its key. `input.rs` reads
  the reports by their descriptor (with the `hid` crate, as touchpads'
  are) and turns them into what a USB keyboard's boot report says, and
  movements. A device that goes with a key down has it let go.
- **The kernel's `usb.rs`** finds Bluetooth controllers (class E0/01/01)
  and carries their commands (class requests on endpoint 0), events (the
  interrupt endpoint) and data (the bulk ones, which in Intel's
  bootloader also take the firmware and bring events); **`bluetooth.rs`**
  starts the controller and runs the host on a thread of its own. It
  keeps a picture of what Bluetooth's doing, which the panel
  (`gui/desktop/bluetooth.rs`) draws, and takes requests from it.
