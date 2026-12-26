"""Writes PDFs that test Genesis's Type 1 and bare CFF font readers, into
%LOCALAPPDATA%/genesis-os/pdf-test:

  type1.pdf  Type 1 fonts made here from Noto Sans glyphs: one with binary
             eexec data and StandardEncoding, one with hex eexec data and
             its own encoding, one in PFB form with plain charstrings. They
             use seac accents, flex, subroutines, div and hint replacement.
  cff.pdf    PyMuPDF's bare CFF fonts (Nimbus) as FontFile3 /Type1C, by
             WinAnsiEncoding and by their own encoding, and one made
             CID-keyed (CIDs not equal to glyph numbers) in a Type0 font.

python pdf/tools/make_font_tests.py
"""
import io
import os
import random
import zlib

import fitz
from fontTools.agl import UV2AGL
from fontTools.cffLib import CFFFontSet, FDArrayIndex, FDSelect, FontDict
from fontTools.pens.basePen import BasePen
from fontTools.ttLib import TTFont

HERE = os.path.dirname(os.path.abspath(__file__))
NOTO = os.path.join(HERE, '..', '..', 'fonts', 'noto')
OUT = os.path.join(os.environ['LOCALAPPDATA'], 'genesis-os', 'pdf-test')


# A small PDF writer.
class Pdf:
    def __init__(self):
        self.objects = []

    def add(self, body):
        self.objects.append(body)
        return len(self.objects)

    def stream(self, data, extra=b'', compress=True):
        if compress:
            data = zlib.compress(data)
            extra += b' /Filter /FlateDecode'
        return self.add(b'<< /Length %d%s >>\nstream\n' % (len(data), extra) + data + b'\nendstream')

    def save(self, path, pages_ref):
        out = bytearray(b'%PDF-1.7\n%\xe2\xe3\xcf\xd3\n')
        offsets = []
        for i, body in enumerate(self.objects):
            offsets.append(len(out))
            out += b'%d 0 obj\n' % (i + 1) + body + b'\nendobj\n'
        catalog = len(self.objects) + 1
        offsets.append(len(out))
        out += b'%d 0 obj\n<< /Type /Catalog /Pages %d 0 R >>\nendobj\n' % (catalog, pages_ref)
        xref = len(out)
        out += b'xref\n0 %d\n0000000000 65535 f \n' % (catalog + 1)
        for o in offsets:
            out += b'%010d 00000 n \n' % o
        out += b'trailer\n<< /Size %d /Root %d 0 R >>\nstartxref\n%d\n%%%%EOF\n' % (catalog + 1, catalog, xref)
        open(path, 'wb').write(out)


def page(pdf, fonts, content, size=(612, 792)):
    resources = b'<< /Font << ' + b' '.join(b'/%s %d 0 R' % (n.encode(), r) for n, r in fonts.items()) + b' >> >>'
    contents = pdf.stream(content)
    pages = len(pdf.objects) + 2
    page_ref = pdf.add(b'<< /Type /Page /Parent %d 0 R /MediaBox [0 0 %d %d] /Resources %s /Contents %d 0 R >>' % (pages, size[0], size[1], resources, contents))
    assert pdf.add(b'<< /Type /Pages /Kids [%d 0 R] /Count 1 >>' % page_ref) == pages
    return pages


def pdf_string(data):
    return b'(' + data.replace(b'\\', b'\\\\').replace(b'(', b'\\(').replace(b')', b'\\)') + b')'


# Type 1: charstrings from TrueType outlines.
OPS = {'hstem': [1], 'vstem': [3], 'vmoveto': [4], 'rlineto': [5], 'hlineto': [6], 'vlineto': [7], 'rrcurveto': [8],
       'closepath': [9], 'callsubr': [10], 'return': [11], 'hsbw': [13], 'endchar': [14], 'rmoveto': [21],
       'hmoveto': [22], 'vhcurveto': [30], 'hvcurveto': [31], 'seac': [12, 6], 'div': [12, 12],
       'callothersubr': [12, 16], 'pop': [12, 17], 'setcurrentpoint': [12, 33]}


def t1_compile(program):
    out = bytearray()
    for item in program:
        if isinstance(item, str):
            out += bytes(OPS[item])
        elif -107 <= item <= 107:
            out.append(item + 139)
        elif 108 <= item <= 1131:
            v = item - 108
            out += bytes([(v >> 8) + 247, v & 255])
        elif -1131 <= item <= -108:
            v = -item - 108
            out += bytes([(v >> 8) + 251, v & 255])
        else:
            out += b'\xff' + item.to_bytes(4, 'big', signed=True)
    return bytes(out)


def encrypt(data, r):
    out = bytearray()
    for p in data:
        c = p ^ (r >> 8)
        r = ((c + r) * 52845 + 22719) & 0xFFFF
        out.append(c)
    return bytes(out)


class Segments(BasePen):
    """Contours as absolute, rounded points; quadratic curves made cubic."""

    def __init__(self, glyphset):
        super().__init__(glyphset)
        self.contours = []

    def _moveTo(self, p):
        self.contours.append([('move', (round(p[0]), round(p[1])))])

    def _lineTo(self, p):
        self.contours[-1].append(('line', (round(p[0]), round(p[1]))))

    def _curveToOne(self, p1, p2, p3):
        self.contours[-1].append(('curve', *[(round(x), round(y)) for x, y in (p1, p2, p3)]))

    def _qCurveToOne(self, p1, p2):
        p0 = self._getCurrentPoint()
        c1 = (p0[0] + (p1[0] - p0[0]) * 2 / 3, p0[1] + (p1[1] - p0[1]) * 2 / 3)
        c2 = (p2[0] + (p1[0] - p2[0]) * 2 / 3, p2[1] + (p1[1] - p2[1]) * 2 / 3)
        self._curveToOne(c1, c2, p2)


def charstring(contours, sbx, width, flex=False, use_div=False, subr_for=None):
    """A Type 1 program drawing `contours` (absolute points), using the
    shorter operators where they fit. With `flex`, the first pair of curves
    becomes a flex; with `use_div`, the first move is computed by div."""
    prog = [sbx, width, 'hsbw']
    # Hint replacement: subr 4 holds the hints.
    prog += [4, 1, 3, 'callothersubr', 'pop', 'callsubr']
    x, y = sbx, 0
    for contour in contours:
        body = []
        for i, seg in enumerate(contour):
            kind, pts = seg[0], seg[1:]
            if kind == 'skip':
                continue
            if kind == 'move':
                dx, dy = pts[0][0] - x, pts[0][1] - y
                if use_div:
                    body += [dx * 4, 4, 'div', dy, 'rmoveto']
                    use_div = False
                elif dy == 0:
                    body += [dx, 'hmoveto']
                elif dx == 0:
                    body += [dy, 'vmoveto']
                else:
                    body += [dx, dy, 'rmoveto']
                x, y = pts[0]
            elif kind == 'line':
                dx, dy = pts[0][0] - x, pts[0][1] - y
                if dy == 0:
                    body += [dx, 'hlineto']
                elif dx == 0:
                    body += [dy, 'vlineto']
                else:
                    body += [dx, dy, 'rlineto']
                x, y = pts[0]
            else:
                (x1, y1), (x2, y2), (x3, y3) = pts
                nxt = contour[i + 1] if i + 1 < len(contour) else None
                if flex and nxt and nxt[0] == 'curve':
                    # Flex: subr 1, the reference point and six points each
                    # followed by subr 2, then subr 0 with the end point.
                    (a1, b1), (a2, b2), (a3, b3) = nxt[1:]
                    body += [1, 'callsubr']
                    ref = (x3, y3)
                    px, py = x, y
                    for p in [ref, (x1, y1), (x2, y2), (x3, y3), (a1, b1), (a2, b2), (a3, b3)]:
                        body += [p[0] - px, p[1] - py, 'rmoveto', 2, 'callsubr']
                        px, py = p
                    body += [50, a3, b3, 0, 'callsubr']
                    contour[i + 1] = ('skip',)
                    x, y = a3, b3
                    flex = False
                    continue
                d = [x1 - x, y1 - y, x2 - x1, y2 - y1, x3 - x2, y3 - y2]
                if d[0] == 0 and d[5] == 0:
                    body += [d[1], d[2], d[3], d[4], 'vhcurveto']
                elif d[1] == 0 and d[4] == 0:
                    body += [d[0], d[2], d[3], d[5], 'hvcurveto']
                else:
                    body += d + ['rrcurveto']
                x, y = x3, y3
        body.append('closepath')
        if subr_for is not None:
            prog += [subr_for(body), 'callsubr']
        else:
            prog += body
    prog.append('endchar')
    return prog


def make_type1(ttf_path, font_name, encoding, hex_eexec=False, pfb=False, len_iv=4):
    """A Type 1 font file of the ASCII letters and some accents (by seac)
    drawn from a TrueType font. `encoding` is 'standard' or a dict of
    code -> name."""
    tt = TTFont(ttf_path)
    gs = tt.getGlyphSet()
    cmap = tt.getBestCmap()
    hmtx = tt['hmtx']
    rng = random.Random(1)
    subrs = [
        t1_compile([3, 0, 'callothersubr', 'pop', 'pop', 'setcurrentpoint', 'return']),
        t1_compile([0, 1, 'callothersubr', 'return']),
        t1_compile([0, 2, 'callothersubr', 'return']),
        t1_compile(['return']),
        t1_compile([0, 20, 'hstem', 500, 20, 'hstem', 'return']),
    ]

    def subr_for(body):
        subrs.append(t1_compile(body + ['return']))
        return len(subrs) - 1

    glyphs = {}
    metrics = {}

    def outline(source):
        pen = Segments(gs)
        gs[source].draw(pen)
        return pen.contours

    def add(name, source, **kw):
        contours = outline(source)
        width = hmtx[source][0]
        xs = [p[0] for c in contours for s in c for p in s[1:]]
        sbx = min(xs) if xs else 0
        glyphs[name] = charstring(contours, sbx, width, **kw)
        metrics[name] = (sbx, width, contours)

    glyphs['.notdef'] = [0, 500, 'hsbw', 'endchar']
    for c in range(32, 127):
        name = UV2AGL.get(c)
        source = tt.getBestCmap().get(c)
        if not name or not source:
            continue
        add(name, source, flex=(name in ('O', 'o')), use_div=(name == 'l'), subr_for=subr_for if name in ('e', 'a') else None)
    for name, char in [('acute', 0xB4), ('tilde', 0x2DC)]:
        add(name, cmap[char])

    # Accented letters by seac: the accent centred over the base, a little
    # above it.
    def box(contours):
        pts = [p for c in contours for s in c for p in s[1:]]
        return min(p[0] for p in pts), min(p[1] for p in pts), max(p[0] for p in pts), max(p[1] for p in pts)

    for name, base, accent, base_code, accent_code in [('Aacute', 'A', 'acute', 65, 0xC2), ('eacute', 'e', 'acute', 101, 0xC2), ('ntilde', 'n', 'tilde', 110, 0xC4)]:
        bsbx, bwidth, bcontours = metrics[base]
        asb, _, acontours = metrics[accent]
        bx0, _, bx1, by1 = box(bcontours)
        ax0, ay0, ax1, _ = box(acontours)
        shift = round((bx0 + bx1) / 2 - (ax0 + ax1) / 2)
        lift = by1 + 40 - ay0 if ay0 < by1 + 40 else 0
        adx = shift - bsbx + asb
        glyphs[name] = [bsbx, bwidth, 'hsbw', asb, adx, lift, base_code, accent_code, 'seac']
        metrics[name] = (bsbx, bwidth, None)

    # The clear text.
    if encoding == 'standard':
        enc = '/Encoding StandardEncoding def\n'
    else:
        enc = '/Encoding 256 array\n0 1 255 {1 index exch /.notdef put} for\n'
        enc += ''.join(f'dup {code} /{name} put\n' for code, name in sorted(encoding.items()) if name in glyphs)
        enc += 'readonly def\n'
    clear = (f'%!PS-AdobeFont-1.0: {font_name} 001.000\n'
             f'11 dict begin\n/FontInfo 2 dict dup begin /FullName ({font_name}) readonly def /Weight (Regular) readonly def end readonly def\n'
             f'/FontName /{font_name} def\n/PaintType 0 def\n/FontType 1 def\n'
             f'/FontMatrix [0.001 0 0 0.001 0 0] readonly def\n{enc}'
             f'/FontBBox {{-200 -300 1200 1000}} readonly def\ncurrentdict end\ncurrentfile eexec\n').encode()

    def cs(data):
        if len_iv < 0:
            return data
        return encrypt(bytes(rng.randrange(256) for _ in range(len_iv)) + data, 4330)

    private = bytearray(b'dup /Private 9 dict dup begin\n/RD{string currentfile exch readstring pop}executeonly def\n'
                        b'/ND{noaccess def}executeonly def\n/NP{noaccess put}executeonly def\n'
                        b'/MinFeature{16 16} def\n/password 5839 def\n/BlueValues [-20 0 500 520] def\n')
    private += b'/lenIV %d def\n' % len_iv
    private += b'/Subrs %d array\n' % len(subrs)
    for i, s in enumerate(subrs):
        data = cs(s)
        private += b'dup %d %d RD ' % (i, len(data)) + data + b' NP\n'
    private += b'ND\n2 index /CharStrings %d dict dup begin\n' % len(glyphs)
    for name, program in glyphs.items():
        data = cs(t1_compile(program))
        private += b'/%s %d RD ' % (name.encode(), len(data)) + data + b' ND\n'
    private += b'end\nend\nreadonly put\nnoaccess put\ndup /FontName get exch definefont pop\nmark currentfile closefile\n'
    encrypted = encrypt(b'\x00\x01\x02\x03' + bytes(private), 55665)
    if hex_eexec:
        h = encrypted.hex()
        encrypted = '\n'.join(h[i:i + 64] for i in range(0, len(h), 64)).encode() + b'\n'
    trailer = b'\n' + (b'0' * 64 + b'\n') * 8 + b'cleartomark\n'
    if pfb:
        def seg(kind, data):
            return bytes([0x80, kind]) + len(data).to_bytes(4, 'little') + data
        data = seg(1, clear) + seg(2, encrypted) + seg(1, trailer) + b'\x80\x03'
    else:
        data = clear + encrypted + trailer
    widths = {name: m[1] for name, m in metrics.items()}
    return data, (len(clear), len(encrypted), len(trailer)), widths


def type1_pdf():
    pdf = Pdf()
    fonts = {}
    lines = []
    win = {c: UV2AGL[c] for c in range(32, 127) if c in UV2AGL}
    win.update({0xC1: 'Aacute', 0xE9: 'eacute', 0xF1: 'ntilde'})
    text = b'The quick brown fox jumps over the lazy dog 0123456789 \xc1\xe9\xf1 O&o'
    cases = [
        ('F1', 'NotoSans.ttf', 'GenesisTestSans', 'standard', dict(), b'/Encoding << /Differences [193 /Aacute 233 /eacute 241 /ntilde] >>', 32),
        ('F2', 'NotoSans-Italic.ttf', 'GenesisTestItalic', win, dict(hex_eexec=True), b'', 4),
        ('F3', 'NotoSansMono.ttf', 'GenesisTestMono', 'standard', dict(pfb=True, len_iv=-1), b'/Encoding /WinAnsiEncoding', 32),
    ]
    y = 740
    for name, ttf, font_name, encoding, kw, enc_entry, flags in cases:
        data, lengths, widths = make_type1(os.path.join(NOTO, ttf), font_name, encoding, **kw)
        extra = b' /Length1 %d /Length2 %d /Length3 %d' % lengths if not kw.get('pfb') else b''
        file_ref = pdf.stream(data, extra)
        codes = {c: win[c] for c in range(32, 256) if c in win}
        widths_list = b' '.join(b'%d' % widths.get(codes.get(c, ''), 0) for c in range(32, 256))
        descriptor = pdf.add(b'<< /Type /FontDescriptor /FontName /%s /Flags %d /FontBBox [-200 -300 1200 1000] /ItalicAngle 0 /Ascent 900 /Descent -250 /CapHeight 700 /StemV 80 /FontFile %d 0 R >>' % (font_name.encode(), flags, file_ref))
        fonts[name] = pdf.add(b'<< /Type /Font /Subtype /Type1 /BaseFont /%s /FirstChar 32 /LastChar 255 /Widths [%s] /FontDescriptor %d 0 R %s >>' % (font_name.encode(), widths_list, descriptor, enc_entry))
        lines.append(b'BT /%s 15 Tf 40 %d Td %s Tj ET' % (name.encode(), y, pdf_string(text)))
        lines.append(b'BT /%s 64 Tf 40 %d Td %s Tj ET' % (name.encode(), y - 90, pdf_string(b'\xc1\xe9\xf1 O&o')))
        y -= 200
    pages = page(pdf, fonts, b'\n'.join(lines))
    pdf.save(os.path.join(OUT, 'type1.pdf'), pages)


def cid_keyed(buf, cid_of):
    """A copy of a bare CFF font made CID-keyed, glyph n getting CID
    cid_of(n)."""
    cff = CFFFontSet()
    cff.decompile(io.BytesIO(buf), None)
    top = cff[cff.fontNames[0]]
    order = top.getGlyphOrder()
    names = ['.notdef'] + ['cid%05d' % cid_of(g) for g in range(1, len(order))]
    cs = top.CharStrings
    cs.charStrings = {new: cs.charStrings[old] for old, new in zip(order, names)}
    top.charset = names
    top.ROS = ('Adobe', 'Identity', 0)
    top.CIDCount = max(cid_of(g) for g in range(len(order))) + 1
    fd = FontDict()
    fd.Private = top.Private
    fd.FontMatrix = [0.001, 0, 0, 0.001, 0, 0]
    array = FDArrayIndex()
    array.append(fd)
    top.FDArray = array
    select = FDSelect()
    select.format = 3
    select.gidArray = [0] * len(order)
    top.FDSelect = select
    del top.rawDict['Private']
    del top.Private
    top.rawDict.pop('Encoding', None)
    out = io.BytesIO()
    cff.compile(out, type("NoFont", (), {"recalcBBoxes": False})())
    return out.getvalue(), order


def cff_pdf():
    pdf = Pdf()
    fonts = {}
    lines = []
    win_text = 'The quick brown fox jumps over the lazy dog 0123456789 éñÁ “fi”'
    # Type1C, by WinAnsiEncoding.
    times = fitz.Font('Times-Roman')
    file_ref = pdf.stream(times.buffer, b' /Subtype /Type1C')
    widths = b' '.join(b'%d' % round(times.text_length(bytes([c]).decode('cp1252', 'replace'), 1000)) for c in range(32, 256))
    d = pdf.add(b'<< /Type /FontDescriptor /FontName /NimbusRoman-Regular /Flags 34 /FontBBox [-200 -300 1200 1000] /ItalicAngle 0 /Ascent 900 /Descent -250 /CapHeight 700 /StemV 80 /FontFile3 %d 0 R >>' % file_ref)
    fonts['F1'] = pdf.add(b'<< /Type /Font /Subtype /Type1 /BaseFont /NimbusRoman-Regular /FirstChar 32 /LastChar 255 /Widths [%s] /FontDescriptor %d 0 R /Encoding /WinAnsiEncoding >>' % (widths, d))
    lines.append(b'BT /F1 16 Tf 40 740 Td %s Tj ET' % pdf_string(win_text.encode('cp1252')))
    lines.append(b'BT /F1 60 Tf 40 660 Td %s Tj ET' % pdf_string('Áéñ&g'.encode('cp1252')))
    # Type1C by its own (standard) encoding, with one difference.
    helv = fitz.Font('Helvetica')
    file_ref = pdf.stream(helv.buffer, b' /Subtype /Type1C')
    std = {0x27: '’', 0x60: '‘'}
    widths = b' '.join(b'%d' % round(helv.text_length(std.get(c, chr(c)) if c != 233 else 'é', 1000)) for c in range(32, 256))
    d = pdf.add(b'<< /Type /FontDescriptor /FontName /NimbusSans-Regular /Flags 32 /FontBBox [-200 -300 1200 1000] /ItalicAngle 0 /Ascent 900 /Descent -250 /CapHeight 700 /StemV 80 /FontFile3 %d 0 R >>' % file_ref)
    fonts['F2'] = pdf.add(b'<< /Type /Font /Subtype /Type1 /BaseFont /NimbusSans-Regular /FirstChar 32 /LastChar 255 /Widths [%s] /FontDescriptor %d 0 R /Encoding << /Differences [233 /eacute] >> >>' % (widths, d))
    lines.append(b'BT /F2 16 Tf 40 560 Td %s Tj ET' % pdf_string(b"Standard encoding: it`s quoted' caf\xe9 (Helvetica-like)"))
    # CID-keyed CFF in a Type0 font: CID = 2 * glyph + 5.
    cour = fitz.Font('Courier')
    data, order = cid_keyed(cour.buffer, lambda g: 0 if g == 0 else 2 * g + 5)
    file_ref = pdf.stream(data, b' /Subtype /CIDFontType0C')
    d = pdf.add(b'<< /Type /FontDescriptor /FontName /NimbusMono-CID /Flags 33 /FontBBox [-200 -300 1200 1000] /ItalicAngle 0 /Ascent 900 /Descent -250 /CapHeight 700 /StemV 80 /FontFile3 %d 0 R >>' % file_ref)
    cid = pdf.add(b'<< /Type /Font /Subtype /CIDFontType0 /BaseFont /NimbusMono-CID /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor %d 0 R /DW 600 >>' % d)
    fonts['F3'] = pdf.add(b'<< /Type /Font /Subtype /Type0 /BaseFont /NimbusMono-CID /Encoding /Identity-H /DescendantFonts [%d 0 R] >>' % cid)
    index = {n: g for g, n in enumerate(order)}
    names = {' ': 'space', ',': 'comma', ':': 'colon', '!': 'exclam', '-': 'hyphen'}
    text = 'CID-keyed CFF: Hello, world! 42'
    codes = b''.join((2 * index[names.get(ch, UV2AGL.get(ord(ch), ch))] + 5).to_bytes(2, 'big') for ch in text)
    lines.append(b'BT /F3 18 Tf 40 480 Td <%s> Tj ET' % codes.hex().encode())
    pages = page(pdf, fonts, b'\n'.join(lines))
    pdf.save(os.path.join(OUT, 'cff.pdf'), pages)


os.makedirs(OUT, exist_ok=True)
type1_pdf()
cff_pdf()
print('wrote', os.path.join(OUT, 'type1.pdf'), 'and cff.pdf')
