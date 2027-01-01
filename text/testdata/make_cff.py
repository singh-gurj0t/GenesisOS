# Makes cff-test.otf: a small OpenType font with CFF (cubic) outlines, for
# testing Genesis's CFF reader against FreeType. Its glyphs are a few of
# Noto Sans's (OFL, which allows derived fonts), converted from quadratic
# to cubic curves exactly, and its charstrings use the compact operators
# (hvcurveto, hhcurveto, rlinecurve...) fontTools' specializer picks.
#
#   python text\testdata\make_cff.py

import os

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.t2CharStringPen import T2CharStringPen
from fontTools.ttLib import TTFont

HERE = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.join(HERE, "..", "..", "fonts", "noto", "NotoSans.ttf")
TEXT = "AaBbGgQqRSWkxyz&@0123589ßéÅ%€ДЖλΩ"


def main():
    src = TTFont(SOURCE)
    cmap = src.getBestCmap()
    glyphs = src.getGlyphSet()
    names = [".notdef"] + sorted({cmap[ord(c)] for c in TEXT if ord(c) in cmap})
    charstrings = {}
    advances = {}
    for name in names:
        width = src["hmtx"][name][0]
        pen = T2CharStringPen(width, glyphs)
        glyphs[name].draw(pen)
        charstrings[name] = pen.getCharString()
        advances[name] = (width, src["hmtx"][name][1])
    fb = FontBuilder(src["head"].unitsPerEm, isTTF=False)
    fb.setupGlyphOrder(names)
    fb.setupCharacterMap({ord(c): cmap[ord(c)] for c in TEXT if ord(c) in cmap})
    fb.setupCFF("GenesisCffTest", {"FullName": "Genesis CFF Test"}, charstrings, {})
    fb.setupHorizontalMetrics(advances)
    fb.setupHorizontalHeader(ascent=1069, descent=-293)
    fb.setupNameTable({"familyName": "Genesis CFF Test", "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=1069, sTypoDescender=-293, usWinAscent=1069, usWinDescent=293)
    fb.setupPost()
    out = os.path.join(HERE, "cff-test.otf")
    fb.save(out)
    print(f"{len(names)} glyphs, {os.path.getsize(out)} bytes")


main()
