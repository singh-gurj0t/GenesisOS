"""Writes kernel/src/keyboard/layouts.rs: what each key types in the InScript
layouts for Hindi (Devanagari) and Punjabi (Gurmukhi), the Government of
India's standard ones, as Windows has them (KBDINHIN.DLL and KBDINPUN.DLL).

Run on Windows: python tools/inscript.py. It only reads the layouts' key
tables, by loading the DLL and calling KbdLayerDescriptor; nothing about
the PC's keyboard settings changes.

Keys are named by what they type on a US keyboard (Genesis's keyboard
driver reads US key positions), unshifted and shifted. Keys typing more
than one character (Windows' "ligatures", like क्ष) are kept whole.
"""
import ctypes
import os
import sys

# Virtual key -> the US characters on that key (unshifted, shifted).
US = {0x20: (' ', ' '), 0xBA: (';', ':'), 0xBB: ('=', '+'), 0xBC: (',', '<'), 0xBD: ('-', '_'),
      0xBE: ('.', '>'), 0xBF: ('/', '?'), 0xC0: ('`', '~'), 0xDB: ('[', '{'), 0xDC: ('\\', '|'),
      0xDD: (']', '}'), 0xDE: ("'", '"')}
for i, shifted in enumerate(')!@#$%^&*('):
    US[0x30 + i] = (str(i), shifted)
for c in range(ord('A'), ord('Z') + 1):
    US[c] = (chr(c).lower(), chr(c))
# Scan code (set 1) -> virtual key on a US keyboard, to check the layout
# puts its keys where a US keyboard has them.
US_SCAN = {0x29: 0xC0, 0x0C: 0xBD, 0x0D: 0xBB, 0x1A: 0xDB, 0x1B: 0xDD, 0x2B: 0xDC, 0x27: 0xBA,
           0x28: 0xDE, 0x33: 0xBC, 0x34: 0xBE, 0x35: 0xBF, 0x39: 0x20}
for i, scan in enumerate(range(0x02, 0x0C)):
    US_SCAN[scan] = 0x31 + i if i < 9 else 0x30
for row, scan in (("QWERTYUIOP", 0x10), ("ASDFGHJKL", 0x1E), ("ZXCVBNM", 0x2C)):
    for i, c in enumerate(row):
        US_SCAN[scan + i] = ord(c)

WCH_NONE, WCH_DEAD, WCH_LGTR = 0xF000, 0xF001, 0xF002


def u8(a):
    return ctypes.c_uint8.from_address(a).value


def u16(a):
    return ctypes.c_uint16.from_address(a).value


def ptr(a):
    return ctypes.c_uint64.from_address(a).value


def read(dll):
    lib = ctypes.WinDLL(os.path.join(os.environ['SystemRoot'], 'System32', dll))
    lib.KbdLayerDescriptor.restype = ctypes.c_void_p
    tables = lib.KbdLayerDescriptor()
    modifiers = ptr(tables + 0)
    max_bits = u16(modifiers + 8)
    columns = [u8(modifiers + 10 + bits) for bits in range(max_bits + 1)]
    # Each scan code's virtual key must be the US one.
    vsc_to_vk, count = ptr(tables + 48), u8(tables + 56)
    for scan, vk in US_SCAN.items():
        got = u16(vsc_to_vk + 2 * scan) & 0xFF if scan < count else None
        assert got == vk, (dll, hex(scan), got, vk)
    lg_max, lg_size, ligatures = u8(tables + 84), u8(tables + 85), ptr(tables + 88)
    ligature = {}
    if ligatures:
        entry = ligatures
        while u8(entry) != 0:
            vk, column = u8(entry), u16(entry + 2)
            chars = [u16(entry + 4 + 2 * i) for i in range(lg_max)]
            ligature[(vk, column)] = ''.join(chr(c) for c in chars if c != WCH_NONE)
            entry += lg_size
    keys = {}
    table = ptr(tables + 8)
    while True:
        entries, n, size = ptr(table), u8(table + 8), u8(table + 9)
        if not entries:
            break
        entry = entries
        while u8(entry) != 0:
            vk = u8(entry)
            if vk in US:
                for shifted in (0, 1):
                    column = columns[1 if shifted else 0]
                    if column >= n:
                        continue
                    wch = u16(entry + 2 + 2 * column)
                    if wch == WCH_LGTR:
                        text = ligature[(vk, column)]
                    elif wch in (WCH_NONE, WCH_DEAD) or wch < 0x20:
                        continue
                    else:
                        text = chr(wch)
                    keys[US[vk][shifted]] = text
            entry += size
        table += 16
    return keys


def main():
    out = ["//! What each key types in the InScript layouts, by the US character on",
           "//! the key. Made by tools/inscript.py from Windows' KBDINHIN.DLL and",
           "//! KBDINPUN.DLL; don't edit by hand.", ""]
    for name, dll, what in (("HINDI", "KBDINHIN.DLL", "Hindi (Devanagari)"), ("PUNJABI", "KBDINPUN.DLL", "Punjabi (Gurmukhi)")):
        keys = read(dll)
        # Only keys that type something other than what a US keyboard does.
        rows = sorted((k, v) for k, v in keys.items() if v != k)
        out.append(f"/// {what}: {len(rows)} keys.")
        out.append(f"pub const {name}: [(u8, &str); {len(rows)}] = [")
        for k, v in rows:
            codes = ' '.join(f'U+{ord(c):04X}' for c in v)
            escaped = v.replace('\\', '\\\\').replace('"', '\\"')
            out.append(f"    ({ord(k)}, \"{escaped}\"), // {k!r}: {codes}")
        out.append("];")
        out.append("")
    path = os.path.join(os.path.dirname(__file__), '..', 'kernel', 'src', 'keyboard', 'layouts.rs')
    open(path, 'w', encoding='utf-8', newline='\n').write('\n'.join(out))
    print('\n'.join(out[:6]), '...', sep='\n')


main()
