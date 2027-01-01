# Writes text/src/unicode/tables.rs from the Unicode Character Database's
# own files (UCD.zip, unzipped), so no property is ever typed from memory.
#
#   python text\tools\unicode.py <folder with the UCD's files>
#
# The tables were made from Unicode 18.0.0's UCD.zip (unicode.org/Public/
# 18.0.0/ucd/UCD.zip, SHA-256 7b3e5555...a0d8), kept outside the repo in
# %LOCALAPPDATA%\genesis-os\unicode\18.0.0\ucd.
#
# Each code point's properties are packed into one 64-bit record; records
# are looked up through a two-level table (blocks of BLOCK code points,
# identical blocks shared).

import os
import re
import sys

UCD = sys.argv[1] if len(sys.argv) > 1 else os.path.expandvars(r"%LOCALAPPDATA%\genesis-os\unicode\18.0.0\ucd")
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src", "unicode", "tables.rs")
BLOCK = 128
MAX = 0x110000


def lines(name):
    with open(os.path.join(UCD, name), encoding="utf-8") as f:
        for raw in f:
            yield raw.rstrip("\n")


def cp_range(text):
    if ".." in text:
        a, b = text.split("..")
        return int(a, 16), int(b, 16)
    return int(text, 16), int(text, 16)


def property_file(name, default=None, field=1, select=None):
    """Values per code point from a `range ; value` file, @missing lines first."""
    values = [default] * MAX
    explicit = []
    for line in lines(name):
        m = re.match(r"#\s*@missing:\s*([0-9A-F.]+)\s*;\s*(.*)$", line)
        if m:
            parts = [p.strip() for p in m.group(2).split(";")]
            if select is not None:
                if parts[0] != select:
                    continue
                parts = parts[1:]
            a, b = cp_range(m.group(1))
            v = parts[field - 1]
            for c in range(a, b + 1):
                values[c] = v
            continue
        line = line.split("#")[0].strip()
        if not line:
            continue
        parts = [p.strip() for p in line.split(";")]
        if select is not None:
            if parts[1] != select:
                continue
            parts = parts[:1] + parts[2:]
            if len(parts) == 1:
                parts.append("Y")
        explicit.append((cp_range(parts[0]), parts[field]))
    for (a, b), v in explicit:
        for c in range(a, b + 1):
            values[c] = v
    return values


def binary_property(name, prop):
    values = [False] * MAX
    for line in lines(name):
        line = line.split("#")[0].strip()
        if not line:
            continue
        parts = [p.strip() for p in line.split(";")]
        if parts[1] == prop:
            a, b = cp_range(parts[0])
            for c in range(a, b + 1):
                values[c] = True
    return values


# Value names, from PropertyValueAliases.txt: short name -> long name.
ALIASES = {}
for line in lines("PropertyValueAliases.txt"):
    line = line.split("#")[0].strip()
    if not line:
        continue
    parts = [p.strip() for p in line.split(";")]
    ALIASES.setdefault(parts[0], []).append(parts[1:])


def short_of(prop):
    """long or short name -> short name"""
    m = {}
    for names in ALIASES[prop]:
        for n in names:
            m[n] = names[0]
    return m


def camel(name):
    return "".join(p[:1].upper() + p[1:] for p in name.split("_"))


def main():
    gc = property_file("extracted/DerivedGeneralCategory.txt", "Cn")
    bc_short = short_of("bc")
    bc = [bc_short[v] for v in property_file("extracted/DerivedBidiClass.txt", "L")]
    lb = property_file("LineBreak.txt", "XX")
    sc_short = short_of("sc")
    sc = property_file("Scripts.txt", "Unknown")
    jt_short = short_of("jt")
    jt = [jt_short[v] for v in property_file("extracted/DerivedJoiningType.txt", "U")]
    insc = property_file("IndicSyllabicCategory.txt", "Other")
    inpc = property_file("IndicPositionalCategory.txt", "NA")
    ccc = [int(v) if v.isdigit() else 0 for v in property_file("extracted/DerivedCombiningClass.txt", "0")]
    gcb = property_file("auxiliary/GraphemeBreakProperty.txt", "Other")
    incb = property_file("DerivedCoreProperties.txt", "None", field=1, select="InCB")
    ea = property_file("EastAsianWidth.txt", "N")
    extpict = binary_property("emoji/emoji-data.txt", "Extended_Pictographic")
    emoji_pres = binary_property("emoji/emoji-data.txt", "Emoji_Presentation")
    di = binary_property("DerivedCoreProperties.txt", "Default_Ignorable_Code_Point")
    mirrored = binary_property("extracted/DerivedBinaryProperties.txt", "Bidi_Mirrored")

    # Enumerations, in the order Unicode lists their values.
    gc_names = [n[0] for n in ALIASES["gc"] if n[0] not in ("C", "L", "LC", "M", "N", "P", "S", "Z")]
    bc_names = [n[0] for n in ALIASES["bc"]]
    lb_names = [n[0] for n in ALIASES["lb"]]
    sc_long = {n[0]: n[1] for n in ALIASES["sc"]}
    sc_names = ["Zyyy", "Zinh", "Zzzz"] + sorted(s for s in sc_long if s not in ("Zyyy", "Zinh", "Zzzz"))
    sc_index = {}
    for i, s in enumerate(sc_names):
        sc_index[s] = i
        sc_index[sc_long[s]] = i
        for names in ALIASES["sc"]:
            if names[0] == s:
                for n in names:
                    sc_index[n] = i
    jt_names = [n[0] for n in ALIASES["jt"]]
    gcb_names = [n[0] for n in ALIASES["GCB"]]
    gcb_short = short_of("GCB")
    insc_names = sorted(set(insc))
    inpc_names = sorted(set(inpc))
    incb_names = ["None", "Linker", "Consonant", "Extend"]
    assert set(incb) <= set(incb_names), set(incb)
    assert len(gc_names) <= 32 and len(bc_names) <= 32 and len(lb_names) <= 64 and len(sc_names) <= 256
    assert len(insc_names) <= 64 and len(inpc_names) <= 16 and len(gcb_names) <= 32 and len(jt_names) <= 8

    fields = [
        ("gc", 5), ("bc", 5), ("lb", 6), ("sc", 8), ("jt", 3), ("insc", 6), ("inpc", 4), ("ccc", 8),
        ("gcb", 5), ("incb", 2), ("wide", 1), ("extpict", 1), ("ignorable", 1), ("mirrored", 1), ("emoji", 1),
    ]
    shifts = {}
    at = 0
    for name, bits in fields:
        shifts[name] = (at, bits)
        at += bits
    assert at <= 64

    gc_i = {n: i for i, n in enumerate(gc_names)}
    bc_i = {n: i for i, n in enumerate(bc_names)}
    lb_i = {n: i for i, n in enumerate(lb_names)}
    jt_i = {n: i for i, n in enumerate(jt_names)}
    gcb_i = {n: i for i, n in enumerate(gcb_names)}
    insc_i = {n: i for i, n in enumerate(insc_names)}
    inpc_i = {n: i for i, n in enumerate(inpc_names)}
    incb_i = {n: i for i, n in enumerate(incb_names)}

    def pack(c):
        v = {
            "gc": gc_i[gc[c]], "bc": bc_i[bc[c]], "lb": lb_i[lb[c]], "sc": sc_index[sc[c]], "jt": jt_i[jt[c]],
            "insc": insc_i[insc[c]], "inpc": inpc_i[inpc[c]], "ccc": ccc[c], "gcb": gcb_i[gcb_short[gcb[c]]],
            "incb": incb_i[incb[c]], "wide": int(ea[c] in ("F", "W", "H")), "extpict": int(extpict[c]),
            "ignorable": int(di[c]), "mirrored": int(mirrored[c]), "emoji": int(emoji_pres[c]),
        }
        r = 0
        for name, bits in fields:
            assert v[name] < (1 << bits), (hex(c), name, v[name])
            r |= v[name] << shifts[name][0]
        return r

    records = {}
    record_list = []
    blocks = {}
    block_list = []
    stage1 = []
    for start in range(0, MAX, BLOCK):
        block = []
        for c in range(start, start + BLOCK):
            r = pack(c)
            if r not in records:
                records[r] = len(record_list)
                record_list.append(r)
            block.append(records[r])
        key = tuple(block)
        if key not in blocks:
            blocks[key] = len(block_list)
            block_list.append(key)
        stage1.append(blocks[key])
    assert len(record_list) < 65536 and len(block_list) < 65536

    # Mirrored pairs and brackets.
    mirrors = []
    for line in lines("BidiMirroring.txt"):
        line = line.split("#")[0].strip()
        if line:
            a, b = [int(p.strip(), 16) for p in line.split(";")]
            mirrors.append((a, b))
    brackets = []
    for line in lines("BidiBrackets.txt"):
        line = line.split("#")[0].strip()
        if line:
            a, b, t = [p.strip() for p in line.split(";")]
            brackets.append((int(a, 16), int(b, 16), t == "o"))
    # Canonical decompositions (one or two characters each) and the
    # compositions that NFC makes.
    decomp = []
    for line in lines("UnicodeData.txt"):
        f = line.split(";")
        if f[5] and not f[5].startswith("<"):
            parts = [int(x, 16) for x in f[5].split()]
            decomp.append((int(f[0], 16), parts[0], parts[1] if len(parts) > 1 else 0))
    excluded = set(i for i, v in enumerate(binary_property("DerivedNormalizationProps.txt", "Full_Composition_Exclusion")) if v)
    compose = sorted((a, b, c) for c, a, b in decomp if b and c not in excluded)

    out = []
    w = out.append
    w("// Generated by text/tools/unicode.py from the Unicode Character Database,")
    w("// version 18.0.0. Don't edit: run the script again instead.")
    w("")
    w("#![allow(dead_code, non_camel_case_types, clippy::all)]")
    w("")
    w("pub const VERSION: (u8, u8, u8) = (18, 0, 0);")
    w("")

    def enum(name, doc, variants, comments=None):
        w(f"/// {doc}")
        w("#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]")
        w("#[repr(u8)]")
        w(f"pub enum {name} {{")
        for i, v in enumerate(variants):
            if comments:
                w(f"    /// {comments[i]}")
            w(f"    {v} = {i},")
        w("}")
        w("")
        w(f"impl {name} {{")
        w(f"    pub const ALL: [{name}; {len(variants)}] = [{', '.join(name + '::' + v for v in variants)}];")
        w("}")
        w("")

    long_of = lambda prop, short: next(n[1] for n in ALIASES[prop] if n[0] == short)
    enum("GeneralCategory", "General_Category.", gc_names, [long_of("gc", n) for n in gc_names])
    enum("BidiClass", "Bidi_Class.", bc_names, [long_of("bc", n) for n in bc_names])
    enum("LineBreak", "Line_Break.", lb_names, [long_of("lb", n) for n in lb_names])
    enum("Script", "Script (ISO 15924 code, with Unicode's name).", sc_names, [sc_long[s] for s in sc_names])
    enum("JoiningType", "Joining_Type.", jt_names, [long_of("jt", n) for n in jt_names])
    enum("IndicSyllabicCategory", "Indic_Syllabic_Category.", [camel(n) for n in insc_names])
    enum("IndicPositionalCategory", "Indic_Positional_Category.", [camel(n) for n in inpc_names])
    enum("GraphemeBreak", "Grapheme_Cluster_Break.", gcb_names, [long_of("GCB", n) for n in gcb_names])
    enum("IndicConjunctBreak", "Indic_Conjunct_Break.", incb_names)

    w("/// Each property's (shift, bits) in a record.")
    for name, (shift, bits) in shifts.items():
        w(f"pub const {name.upper()}: (u32, u32) = ({shift}, {bits});")
    w("")
    w(f"pub const BLOCK_SHIFT: u32 = {BLOCK.bit_length() - 1};")
    w(f"pub static STAGE1: [u16; {len(stage1)}] = [{', '.join(map(str, stage1))}];")
    flat = [i for b in block_list for i in b]
    w(f"pub static STAGE2: [u16; {len(flat)}] = [{', '.join(map(str, flat))}];")
    w(f"pub static RECORDS: [u64; {len(record_list)}] = [{', '.join(hex(r) for r in record_list)}];")
    w("")
    w("/// (character, its mirror image), sorted.")
    w(f"pub static MIRRORS: [(u32, u32); {len(mirrors)}] = [{', '.join(f'(0x{a:X}, 0x{b:X})' for a, b in sorted(mirrors))}];")
    w("/// (bracket, its pair, whether it opens), sorted.")
    w(f"pub static BRACKETS: [(u32, u32, bool); {len(brackets)}] = [{', '.join(f'(0x{a:X}, 0x{b:X}, {str(o).lower()})' for a, b, o in sorted(brackets))}];")
    w("/// (character, first, second or 0): canonical decompositions, sorted.")
    w(f"pub static DECOMPOSITIONS: [(u32, u32, u32); {len(decomp)}] = [{', '.join(f'(0x{a:X}, 0x{b:X}, 0x{c:X})' for a, b, c in sorted(decomp))}];")
    w("/// (first, second, composite): canonical compositions, sorted.")
    w(f"pub static COMPOSITIONS: [(u32, u32, u32); {len(compose)}] = [{', '.join(f'(0x{a:X}, 0x{b:X}, 0x{c:X})' for a, b, c in compose)}];")
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(out) + "\n")
    size = len(stage1) * 2 + len(flat) * 2 + len(record_list) * 8 + len(mirrors) * 8 + len(brackets) * 12 + len(decomp) * 12 + len(compose) * 12
    print(f"{len(record_list)} records, {len(block_list)} blocks of {BLOCK}: about {size // 1024} KB of tables")


main()
