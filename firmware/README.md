# Wi-Fi and Bluetooth firmware

`iwlwifi\` holds Intel's firmware for the Wi-Fi in the HP Victus 15 (Intel
Wi-Fi 6E AX211: an "So" chip with a "Gf" radio). The build copies it to
`genesis\firmware` on the boot drive, where the `wifi` command reads it.
There's no Wi-Fi driver yet. The `wifi` command checks that the files
are whole and fit the card. `wifi start` tries starting the card with
them, then stops it again (not yet tried on the laptop).

| File | Bytes | What it is |
|---|---|---|
| `iwlwifi-so-a0-gf-a0-89.ucode` | 1,737,112 | The firmware, API version 89 (it says version 89.a67023b2.0, "release/core86:signed_remote:a67023b2"): the card's loader and 58 sections, 1645 KB in all |
| `iwlwifi-so-a0-gf-a0.pnvm` | 55,152 | Its radio settings: 4 blocks, one per variant of the radio module, all for the So chip with the Gf radio |

Downloaded on 30 Nov 2026 from the linux-firmware collection on kernel.org:

    https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/intel/iwlwifi/<file>

They match the copy on linux-firmware's GitLab mirror
(gitlab.com/kernel-firmware/linux-firmware) byte for byte: their git blob
IDs are the same.

| File | SHA-256 | Git blob |
|---|---|---|
| `iwlwifi-so-a0-gf-a0-89.ucode` | `fb3025e8033cd3e5a2872f3edbd475dc7d8a046041def6aae01e8db8cc6f3795` | `665860e9304fca3cb870670e21d0dcfd08e32565` |
| `iwlwifi-so-a0-gf-a0.pnvm` | `1597d11ad821a8e0c313c8bcac6201522407b10f60c78740bc057fac7f148d62` | `3583fff220d8353376185f8893c9311f256572fa` |

These files aren't on Genesis's signed list, because the card checks them
itself: each part of the firmware starts with Intel's signature, and the
card runs nothing that doesn't check out.

`cargo test -p genesis-wifi` also tests the firmware readers on these
files when they're here. Without them, those two tests are skipped.

**Licence:** they're Intel's, under its firmware licence
(`LICENCE.iwlwifi_firmware` in linux-firmware). That licence allows
sharing them unchanged in binary form, with Intel's copyright notice and
disclaimer. It doesn't allow reverse engineering, decompiling or
disassembling them. Genesis only reads the file's layout, as Linux does.
If you share Genesis with these files included, include that licence
too. Read the licence for the exact terms.

## Bluetooth

`ibt\` is for Intel's firmware for the AX211's Bluetooth (a USB device,
8087:0033, on the Victus's port 10). The build copies it to
`genesis\firmware` too, where `bluetooth start` reads it. The controller
names the files it needs (`bluetooth start` says, from its version):
Linux names them from its CNVi and CNVR, and for the AX211's "Solar"
controller they're expected to be

| File | Bytes | What it is |
|---|---|---|
| `ibt-0040-0041.sfi` | 721,300 | The firmware (build 75, week 39 of 2026): Intel's signed headers (RSA and ECDSA), then 2,910 secure send commands' worth of HCI commands, started at 0x100800 |
| `ibt-0040-0041.ddc` | 9 | Its device configuration: two records |

Downloaded on 22 Dec 2026 from linux-firmware's GitLab mirror:

    https://gitlab.com/kernel-firmware/linux-firmware/-/raw/main/intel/<file>

Their SHA-256 and git blob IDs are the ones GitLab's API gives for the
files in linux-firmware:

| File | SHA-256 | Git blob |
|---|---|---|
| `ibt-0040-0041.sfi` | `38fd572c478686917f6a48bae1660129b6a4b53c0e36003bf393b49b3801a059` | `771a6d1a378a784c4c1d38d46e8510f533f21263` |
| `ibt-0040-0041.ddc` | `fe272982577efdc289cfe3e8bedafca607c0b7d6c9df1aab1880e22ef930d077` | `6e067796ed5e452f5914f576e750263123672c02` |

`cargo test -p genesis-bluetooth` reads them when they're here. They're
under Intel's Bluetooth firmware licence (`LICENCE.ibt_firmware` in
linux-firmware): read it before sharing them. Like the Wi-Fi files,
they aren't on Genesis's signed list: the controller checks Intel's
signature on the firmware before it runs any of it.
