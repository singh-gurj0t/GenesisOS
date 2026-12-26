"""Writes audio/src/mp3/tables.rs: the MP3 tables that can't be worked out,
only copied from ISO/IEC 11172-3 (its Huffman code trees, the synthesis
window and the scalefactor bands), taken from pdmp3.c, a public domain
(Unlicense) MP3 decoder by Krister Lagerström:
https://github.com/technosaurus/PDMP3 (pdmp3.c, Git blob f5bed00b...).

python audio/tools/mp3_tables.py path/to/pdmp3.c

Each Huffman table is cut out by its own `g_huffman_table_N[len]` marker
(pdmp3's own index points table 33 into table 24) and its length checked;
the synthesis window's values are whole multiples of 2^-16 and are kept as
those whole numbers (checked to be within 1e-6 of one).
"""
import os
import re
import sys

source = open(sys.argv[1], encoding='utf-8', errors='replace').read()

# --- Huffman trees.
start = source.index('static const unsigned short g_huffman_table[] = {')
end = source.index('};', start)
body = source[start:end]
markers = list(re.finditer(r'g_huffman_table_(\d+)\[(\d+)\]', body))
huffman = {}
for i, m in enumerate(markers):
    chunk_end = markers[i + 1].start() if i + 1 < len(markers) else len(body)
    chunk = body[m.end():chunk_end]
    chunk = re.sub(r'//[^\n]*', '', chunk)
    values = [int(v, 16) for v in re.findall(r'0x[0-9a-fA-F]+', chunk)]
    number, length = int(m.group(1)), int(m.group(2))
    assert len(values) == length, (number, len(values), length)
    huffman[number] = values
# Which tree and how many extra bits ("linbits") each table number has.
index = re.findall(r'\{\s*(NULL|g_huffman_table\s*(?:\+\s*\d+)?)\s*,\s*(\d+)\s*,\s*(\d+)\s*\}\s*,\s*/\*\s*Table\s+(\d+)', source)
assert len(index) == 34, len(index)
trees, linbits = [], []
for _, treelen, bits, number in index:
    number, treelen = int(number), int(treelen)
    # The tree holding table `number`'s codes: its own, or the one it shares.
    if treelen == 0:
        trees.append(None)
    elif number in huffman:
        trees.append(number)
    elif 16 <= number <= 23:
        trees.append(16)
    elif 24 <= number <= 31:
        trees.append(24)
    else:
        raise SystemExit(f'table {number}: no tree')
    linbits.append(int(bits))

# --- The synthesis window: 512 values, multiples of 2^-16.
start = source.index('g_synth_dtbl[512] = {')
end = source.index('}', start + 20)
window_values = [float(v) for v in re.findall(r'-?\d+\.\d+', source[start:end])]
assert len(window_values) == 512, len(window_values)
window = []
for v in window_values:
    w = round(v * 65536)
    assert abs(w / 65536 - v) < 1e-6, v
    window.append(w)

# --- Scalefactor bands for 44.1, 48 and 32 kHz.
start = source.index('g_sf_band_indices[3 /* Sampling freq. */] = {')
end = source.index('};', start)
groups = re.findall(r'\{([\d,\s]+)\}', source[start:end])
assert len(groups) == 6, len(groups)
bands = [[int(v) for v in g.split(',')] for g in groups]
long_bands, short_bands = bands[0::2], bands[1::2]
assert all(len(b) == 23 and b[-1] == 576 for b in long_bands)
assert all(len(b) == 14 and b[-1] == 192 for b in short_bands)

out = ['//! MP3\'s tables from ISO/IEC 11172-3 that can only be copied: the Huffman',
       '//! code trees, the synthesis window and the scalefactor bands. Taken from',
       '//! pdmp3 (public domain, Unlicense; https://github.com/technosaurus/PDMP3)',
       '//! by audio/tools/mp3_tables.py: don\'t edit by hand.',
       '',
       '/// The Huffman trees, each a list of nodes: a node whose high byte is 0 is',
       '/// a leaf holding x << 4 | y; otherwise its high byte says how far on the',
       '/// branch for a 0 bit is, and its low byte the branch for a 1 bit (a',
       '/// distance of 250 or more means "go that far and look again").']
for number in sorted(huffman):
    values = huffman[number]
    rows = [', '.join(f'0x{v:04x}' for v in values[i:i + 12]) for i in range(0, len(values), 12)]
    out.append(f'static TREE_{number}: [u16; {len(values)}] = [')
    out += [f'    {row},' for row in rows]
    out.append('];')
out.append('')
out.append('/// For each table number (0-33): its tree (None: every value is 0), and')
out.append('/// how many extra bits follow a 15 ("linbits").')
out.append('pub static TABLES: [(Option<&[u16]>, u32); 34] = [')
for tree, bits in zip(trees, linbits):
    out.append(f'    ({"None" if tree is None else f"Some(&TREE_{tree})"}, {bits}),')
out.append('];')
out.append('')
out.append('/// The synthesis window D[0..512], in units of 2^-16.')
out.append('pub static WINDOW: [i32; 512] = [')
out += ['    ' + ', '.join(str(v) for v in window[i:i + 16]) + ',' for i in range(0, 512, 16)]
out.append('];')
out.append('')
out.append('/// Where each long block\'s 22 scalefactor bands start, at 44.1, 48 and 32 kHz.')
out.append('pub static LONG_BANDS: [[u16; 23]; 3] = [')
out += ['    [' + ', '.join(map(str, b)) + '],' for b in long_bands]
out.append('];')
out.append('')
out.append('/// The same for short blocks\' 13 bands (in each window\'s own lines).')
out.append('pub static SHORT_BANDS: [[u16; 14]; 3] = [')
out += ['    [' + ', '.join(map(str, b)) + '],' for b in short_bands]
out.append('];')
out.append('')
path = os.path.join(os.path.dirname(__file__), '..', 'src', 'mp3', 'tables.rs')
os.makedirs(os.path.dirname(path), exist_ok=True)
open(path, 'w', encoding='utf-8', newline='\n').write('\n'.join(out))
print(f'{len(huffman)} trees, {sum(map(len, huffman.values()))} nodes; window, {len(long_bands)} band tables -> {path}')
