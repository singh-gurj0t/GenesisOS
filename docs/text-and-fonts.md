# Text and fonts

Genesis draws its own text, from its own font reader to its own shaping:
text in any size and the world's scripts, all our own. `textdemo` shows it
in Genesis.

## The fonts

`fonts/` holds Google's Noto fonts (`fonts/noto`, under the SIL Open Font
License: Latin, Greek and Cyrillic upright and italic, monospaced,
Devanagari, Gurmukhi and Arabic), copied to the boot drive for programs; and
Noto Sans turned into glyph bitmaps at build time, with `text/`, for the
desktop and apps. The fonts keep their own license (see
[License](../README.md#license)).

## The text engine

`text/` is an OpenType and TrueType reader (TrueType and CFF outlines,
variable fonts), an anti-aliased rasterizer, shaping (OpenType's GSUB and
GPOS, with Arabic and the Indic scripts: Devanagari, Gurmukhi and the
rest), the Unicode Bidi algorithm and line breaking, font fallback, and a
glyph cache. Its Unicode tables are generated from Unicode's own data
(`text/tools/unicode.py`).

It's tested on the build machine: glyphs against FreeType's, shaping
against HarfBuzz's, and Unicode's own conformance tests when the data is
present ([Testing](testing.md#tests-on-the-build-machine) has the command).

## Text in apps

Windows draw text in Noto Sans: `draw_text`, or `draw_text_in` with a size
from `genesis::gui::fonts` ([Writing an app](writing-apps.md#apps-with-windows)).

Browser sets pages' text with it, reading the fonts from the boot drive
([Browser](browser.md#style-sheets-and-layout)); [Limits](limits.md#browser)
says what it doesn't do yet.
