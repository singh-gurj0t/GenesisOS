"""Generates src/uniprops.rs: the Unicode properties regular expressions'
\\p{...} can name (General_Category, Script, Script_Extensions and the
binary properties ECMAScript lists), from the Unicode Character Database.

    python -I tools/uniprops.py <ucd dir> <unicode version> src/uniprops.rs

Characters assigned after <unicode version> (by DerivedAge.txt) are left
out (unassigned, script Unknown), so the tables can match an older
version than the UCD's: test262's property-escape tests are generated
from one version, and the tables follow it.
"""
import os
import sys

ucd, version, out_path = sys.argv[1], sys.argv[2], sys.argv[3]
MAX = 0x10FFFF


def ver(v):
    return tuple(int(x) for x in v.split('.'))


def lines(name):
    for line in open(os.path.join(ucd, name), encoding='utf-8'):
        line = line.split('#', 1)[0].strip()
        if line:
            yield [x.strip() for x in line.split(';')]


def cps(field):
    if '..' in field:
        a, b = field.split('..')
        return int(a, 16), int(b, 16)
    c = int(field, 16)
    return c, c


def merge(rs):
    rs = sorted(rs)
    out = []
    for a, b in rs:
        if out and a <= out[-1][1] + 1:
            out[-1] = (out[-1][0], max(out[-1][1], b))
        else:
            out.append((a, b))
    return out


def subtract(rs, minus):
    """rs minus minus (both merged)."""
    out = []
    j = 0
    for a, b in rs:
        while j < len(minus) and minus[j][1] < a:
            j += 1
        k = j
        while a <= b:
            if k < len(minus) and minus[k][0] <= b:
                lo, hi = minus[k]
                if lo > a:
                    out.append((a, lo - 1))
                a = max(a, hi + 1)
                k += 1
            else:
                out.append((a, b))
                break
    return out


def complement(rs):
    out = []
    at = 0
    for a, b in rs:
        if a > at:
            out.append((at, a - 1))
        at = b + 1
    if at <= MAX:
        out.append((at, MAX))
    return out


# What's newer than the version wanted.
newer = merge(cps(f[0]) for f in lines('DerivedAge.txt') if ver(f[1]) > ver(version))


def prop_file(name, wanted=None):
    props = {}
    for f in lines(name):
        if len(f) < 2:
            continue
        p = f[1]
        if wanted is not None and p not in wanted:
            continue
        props.setdefault(p, []).append(cps(f[0]))
    return {p: subtract(merge(r), newer) for p, r in props.items()}


# General_Category: the two-letter values, then the groups and aliases.
gc = {}
for f in lines('extracted/DerivedGeneralCategory.txt'):
    gc.setdefault(f[1], []).append(cps(f[0]))
gc = {k: merge(v) for k, v in gc.items()}
cn = merge(gc.get('Cn', []) + newer)
gc = {k: subtract(v, newer) for k, v in gc.items()}
gc['Cn'] = cn
gc_names = {}  # name -> [two-letter values]
for line in open(os.path.join(ucd, 'PropertyValueAliases.txt'), encoding='utf-8'):
    if not line.startswith('gc '):
        continue
    body, _, comment = line.partition('#')
    fields = [x.strip() for x in body.split(';')][1:]
    parts = [x.strip() for x in comment.split('|')] if comment.strip() else [fields[0]]
    for n in fields:
        if n:
            gc_names[n] = parts
# LC's comment is "Ll | Lt | Lu" too; L etc. list theirs.

# Scripts.
script_long = {}  # short -> long
script_names = {}  # any accepted name -> long
for f in lines('PropertyValueAliases.txt'):
    if f[0] != 'sc':
        continue
    short, long_ = f[1], f[2]
    script_long[short] = long_
    for n in f[1:]:
        script_names[n] = long_
sc = {}
for f in lines('Scripts.txt'):
    sc.setdefault(f[1], []).append(cps(f[0]))
sc = {k: subtract(merge(v), newer) for k, v in sc.items()}
listed = merge(r for v in sc.values() for r in v)
sc['Unknown'] = complement(listed)
# Script_Extensions: a script's own characters, less those listed with
# extensions, plus those listed with it.
scx_listed = {}
scx_all = []
for f in lines('ScriptExtensions.txt'):
    r = cps(f[0])
    scx_all.append(r)
    for s in f[1].split():
        scx_listed.setdefault(script_long[s], []).append(r)
scx_all = merge(scx_all)
scx = {}
for long_ in set(script_long.values()):
    own = subtract(sc.get(long_, []), scx_all)
    scx[long_] = subtract(merge(own + scx_listed.get(long_, [])), newer)

# Binary properties ECMAScript has (long name, aliases).
BINARY = '''ASCII_Hex_Digit Alphabetic Bidi_Control Bidi_Mirrored Case_Ignorable Cased
Changes_When_Casefolded Changes_When_Casemapped Changes_When_Lowercased
Changes_When_NFKC_Casefolded Changes_When_Titlecased Changes_When_Uppercased Dash
Default_Ignorable_Code_Point Deprecated Diacritic Emoji Emoji_Component Emoji_Modifier
Emoji_Modifier_Base Emoji_Presentation Extended_Pictographic Extender Grapheme_Base
Grapheme_Extend Hex_Digit IDS_Binary_Operator IDS_Trinary_Operator ID_Continue ID_Start
Ideographic Join_Control Logical_Order_Exception Lowercase Math Noncharacter_Code_Point
Pattern_Syntax Pattern_White_Space Quotation_Mark Radical Regional_Indicator
Sentence_Terminal Soft_Dotted Terminal_Punctuation Unified_Ideograph Uppercase
Variation_Selector White_Space XID_Continue XID_Start'''.split()
binary = {}
for name in ['PropList.txt', 'DerivedCoreProperties.txt', 'emoji/emoji-data.txt',
             'extracted/DerivedBinaryProperties.txt', 'DerivedNormalizationProps.txt']:
    for p, r in prop_file(name, set(BINARY)).items():
        binary[p] = merge(binary.get(p, []) + r)
missing = [b for b in BINARY if b not in binary]
assert not missing, missing
binary['ASCII'] = [(0, 0x7F)]
binary['Any'] = [(0, MAX)]
binary['Assigned'] = complement(cn)
binary_aliases = {}
for f in lines('PropertyAliases.txt'):
    if f[1] in binary:
        for n in [f[0]] + f[2:]:
            if n != f[1]:
                binary_aliases[n] = f[1]

# Output.
out = []
w = out.append
w('//! The Unicode properties regular expressions can name with `\\p{...}`:\n')
w(f'//! General_Category, Script, Script_Extensions and binary properties, as\n')
w(f'//! of Unicode {version} (from the {os.path.basename(os.path.dirname(ucd.rstrip("/").rstrip(chr(92))))} UCD).\n')
w('//! Generated by tools/uniprops.py: don\'t edit by hand.\n\n')
w('pub type Ranges = &\'static [(u32, u32)];\n\n')
tables = {}


def table(key, rs):
    name = key.upper().replace('-', '_')
    tables[name] = rs
    return name


def emit_map(title, entries):
    """entries: [(name, table name)] sorted by name."""
    w(f'pub static {title}: [(&str, Ranges); {len(entries)}] = [\n')
    for n, t in entries:
        w(f'    ("{n}", &{t}),\n')
    w('];\n\n')


def emit_aliases(title, pairs):
    pairs = sorted(pairs)
    w(f'pub static {title}: [(&str, &str); {len(pairs)}] = [\n')
    for a, b in pairs:
        w(f'    ("{a}", "{b}"),\n')
    w('];\n\n')


emit_map('GENERAL_CATEGORY', sorted((k, table('GC_' + k, v)) for k, v in gc.items()))
w('/// Every General_Category name and alias, and the two-letter values it\n/// stands for.\n')
pairs = sorted(gc_names.items())
w(f'pub static GC_NAMES: [(&str, &[&str]); {len(pairs)}] = [\n')
for n, parts in pairs:
    w(f'    ("{n}", &[{", ".join(chr(34) + p + chr(34) for p in parts)}]),\n')
w('];\n\n')
emit_map('SCRIPT', sorted((k, table('SC_' + k, v)) for k, v in sc.items()))
emit_map('SCRIPT_EXTENSIONS', sorted((k, table('SCX_' + k, v)) for k, v in scx.items() if k in sc or v))
emit_aliases('SCRIPT_NAMES', script_names.items())
emit_map('BINARY', sorted((k, table('BIN_' + k, v)) for k, v in binary.items()))
emit_aliases('BINARY_ALIASES', binary_aliases.items())
for name, rs in tables.items():
    w(f'static {name}: [(u32, u32); {len(rs)}] = [')
    w(','.join(f'(0x{a:X},0x{b:X})' for a, b in rs))
    w('];\n')
open(out_path, 'w', encoding='utf-8', newline='\n').write(''.join(out))
print('ok', len(tables), 'tables', sum(len(r) for r in tables.values()), 'ranges')
