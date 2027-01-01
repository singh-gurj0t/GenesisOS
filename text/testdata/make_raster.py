# Makes raster-ref.bin: glyphs from each of Genesis's fonts drawn by
# FreeType (unhinted, anti-aliased: FT_LOAD_NO_HINTING | FT_LOAD_RENDER),
# at several sizes, weights and sub-pixel offsets. The rasterizer test
# (tests/raster.rs) draws the same glyphs and compares pixel by pixel.
#
#   python text\testdata\make_raster.py
#
# Format (zlib-compressed): "GTXR", count (u32), then per glyph: font (u8),
# weight (u16), size in 1/64 px (u32), x offset in 1/64 px (i8), glyph
# (u16), left (i16), top (i16), width (u16), height (u16), coverage.

import os
import random
import struct
import zlib

from fontTools.ttLib import TTFont

import ftlib

HERE = os.path.dirname(os.path.abspath(__file__))
FONTS = os.path.join(HERE, "..", "..", "fonts", "noto")

# (file, characters to include)
SETS = [
    ("NotoSans.ttf", "AaBgjQRSWkxyz058&@ßéÅœ%ﬁ€ДЖжλΩ"),
    ("NotoSans-Italic.ttf", "AafgkQRSxyz3&ßéœ"),
    ("NotoSansDevanagari.ttf", "कखगघङचजझञटडणतदनपफबमयरलवशषसहािीुूेैोौंःँ्ॐ"),
    ("NotoSansGurmukhi.ttf", "ਕਖਗਘਚਜਟਡਣਤਦਨਪਬਮਯਰਲਵਸਹਾਿੀੁੂੇੈੋੌਂੱ੍"),
    ("NotoSansArabic.ttf", "ابتثجحخدذرزسشصضطظعغفقكلمنهوي٠١٢"),
    ("NotoSansMono.ttf", "AaBgjQ0@&{}"),
    # CFF outlines (made by make_cff.py from Noto Sans).
    ("../../text/testdata/cff-test.otf", "AaBbGgQqRSWkxyz&@0123589ßéÅ%€ДЖλΩ"),
]
WEIGHTS = [400, 700, 560]
SIZES = [10 * 64, 13 * 64 + 32, 16 * 64, 30 * 64]
OFFSETS = [0, 16, 32, 48]  # 1/64 px, at 16 px only


def main():
    rng = random.Random(1)
    out = bytearray()
    count = 0
    for index, (name, chars) in enumerate(SETS):
        path = os.path.join(FONTS, name)
        tt = TTFont(path)
        cmap = tt.getBestCmap()
        order = tt.getGlyphOrder()
        gids = sorted({tt.getGlyphID(cmap[ord(c)]) for c in chars if ord(c) in cmap})
        # Some glyphs only shaping reaches (ligatures, conjuncts, forms).
        if "fvar" in tt:
            gids += rng.sample(range(1, len(order)), 4)
        face = ftlib.FtFace(path)
        for weight in WEIGHTS if "fvar" in tt else [400]:
            face.set_weight(weight, "fvar" in tt)
            for size in SIZES:
                for gid in gids:
                    for xoff in OFFSETS if size == 16 * 64 else [0]:
                        left, top, w, h, data = face.render(gid, size, xoff)
                        out += struct.pack("<BHIbHhhHH", index, weight, size, xoff, gid, left, top, w, h) + data
                        count += 1
    blob = b"GTXR" + struct.pack("<I", count) + bytes(out)
    with open(os.path.join(HERE, "raster-ref.bin"), "wb") as f:
        f.write(zlib.compress(blob, 9))
    print(f"{count} glyphs from FreeType {ftlib.freetype_version()}, {len(blob)} bytes, {os.path.getsize(os.path.join(HERE, 'raster-ref.bin'))} compressed")


main()
