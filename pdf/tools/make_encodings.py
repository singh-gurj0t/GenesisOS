"""Writes pdf/src/encoding_tables.rs: the simple fonts' encodings (ISO
32000-1, Annex D) as characters, and the common Adobe Glyph List names.
WinAnsiEncoding and MacRomanEncoding come from Python's own cp1252 and
mac_roman codecs (with PDF's differences); StandardEncoding's upper half
and the glyph names are listed here.

python pdf/tools/make_encodings.py
"""
import os
import unicodedata

# StandardEncoding's codes 0xA1-0xFB (the rest are ASCII, but 0x27 is
# quoteright and 0x60 quoteleft).
STANDARD_HIGH = {
    0xA1: 'exclamdown', 0xA2: 'cent', 0xA3: 'sterling', 0xA4: 'fraction', 0xA5: 'yen', 0xA6: 'florin',
    0xA7: 'section', 0xA8: 'currency', 0xA9: 'quotesingle', 0xAA: 'quotedblleft', 0xAB: 'guillemotleft',
    0xAC: 'guilsinglleft', 0xAD: 'guilsinglright', 0xAE: 'fi', 0xAF: 'fl', 0xB1: 'endash', 0xB2: 'dagger',
    0xB3: 'daggerdbl', 0xB4: 'periodcentered', 0xB6: 'paragraph', 0xB7: 'bullet', 0xB8: 'quotesinglbase',
    0xB9: 'quotedblbase', 0xBA: 'quotedblright', 0xBB: 'guillemotright', 0xBC: 'ellipsis', 0xBD: 'perthousand',
    0xBF: 'questiondown', 0xC1: 'grave', 0xC2: 'acute', 0xC3: 'circumflex', 0xC4: 'tilde', 0xC5: 'macron',
    0xC6: 'breve', 0xC7: 'dotaccent', 0xC8: 'dieresis', 0xCA: 'ring', 0xCB: 'cedilla', 0xCD: 'hungarumlaut',
    0xCE: 'ogonek', 0xCF: 'caron', 0xD0: 'emdash', 0xE1: 'AE', 0xE3: 'ordfeminine', 0xE8: 'Lslash',
    0xE9: 'Oslash', 0xEA: 'OE', 0xEB: 'ordmasculine', 0xF1: 'ae', 0xF5: 'dotlessi', 0xF8: 'lslash',
    0xF9: 'oslash', 0xFA: 'oe', 0xFB: 'germandbls',
}

# Glyph names -> characters: ASCII's and Latin-1's, and the rest of
# WinAnsi's, MacRoman's and Standard's.
NAMES = {
    'space': ' ', 'exclam': '!', 'quotedbl': '"', 'numbersign': '#', 'dollar': '$', 'percent': '%',
    'ampersand': '&', 'quotesingle': "'", 'quoteright': '’', 'parenleft': '(', 'parenright': ')',
    'asterisk': '*', 'plus': '+', 'comma': ',', 'hyphen': '-', 'period': '.', 'slash': '/', 'zero': '0',
    'one': '1', 'two': '2', 'three': '3', 'four': '4', 'five': '5', 'six': '6', 'seven': '7', 'eight': '8',
    'nine': '9', 'colon': ':', 'semicolon': ';', 'less': '<', 'equal': '=', 'greater': '>', 'question': '?',
    'at': '@', 'bracketleft': '[', 'backslash': '\\', 'bracketright': ']', 'asciicircum': '^',
    'underscore': '_', 'grave': '`', 'quoteleft': '‘', 'braceleft': '{', 'bar': '|', 'braceright': '}',
    'asciitilde': '~', 'exclamdown': '¡', 'cent': '¢', 'sterling': '£', 'currency': '¤', 'yen': '¥',
    'brokenbar': '¦', 'section': '§', 'dieresis': '¨', 'copyright': '©', 'ordfeminine': 'ª',
    'guillemotleft': '«', 'logicalnot': '¬', 'registered': '®', 'macron': '¯', 'degree': '°',
    'plusminus': '±', 'twosuperior': '²', 'threesuperior': '³', 'acute': '´', 'mu': 'µ', 'paragraph': '¶',
    'periodcentered': '·', 'cedilla': '¸', 'onesuperior': '¹', 'ordmasculine': 'º', 'guillemotright': '»',
    'onequarter': '¼', 'onehalf': '½', 'threequarters': '¾', 'questiondown': '¿', 'Agrave': 'À',
    'Aacute': 'Á', 'Acircumflex': 'Â', 'Atilde': 'Ã', 'Adieresis': 'Ä', 'Aring': 'Å', 'AE': 'Æ',
    'Ccedilla': 'Ç', 'Egrave': 'È', 'Eacute': 'É', 'Ecircumflex': 'Ê', 'Edieresis': 'Ë', 'Igrave': 'Ì',
    'Iacute': 'Í', 'Icircumflex': 'Î', 'Idieresis': 'Ï', 'Eth': 'Ð', 'Ntilde': 'Ñ', 'Ograve': 'Ò',
    'Oacute': 'Ó', 'Ocircumflex': 'Ô', 'Otilde': 'Õ', 'Odieresis': 'Ö', 'multiply': '×', 'Oslash': 'Ø',
    'Ugrave': 'Ù', 'Uacute': 'Ú', 'Ucircumflex': 'Û', 'Udieresis': 'Ü', 'Yacute': 'Ý', 'Thorn': 'Þ',
    'germandbls': 'ß', 'agrave': 'à', 'aacute': 'á', 'acircumflex': 'â', 'atilde': 'ã', 'adieresis': 'ä',
    'aring': 'å', 'ae': 'æ', 'ccedilla': 'ç', 'egrave': 'è', 'eacute': 'é', 'ecircumflex': 'ê',
    'edieresis': 'ë', 'igrave': 'ì', 'iacute': 'í', 'icircumflex': 'î', 'idieresis': 'ï', 'eth': 'ð',
    'ntilde': 'ñ', 'ograve': 'ò', 'oacute': 'ó', 'ocircumflex': 'ô', 'otilde': 'õ', 'odieresis': 'ö',
    'divide': '÷', 'oslash': 'ø', 'ugrave': 'ù', 'uacute': 'ú', 'ucircumflex': 'û', 'udieresis': 'ü',
    'yacute': 'ý', 'thorn': 'þ', 'ydieresis': 'ÿ', 'Euro': '€', 'quotesinglbase': '‚', 'florin': 'ƒ',
    'quotedblbase': '„', 'ellipsis': '…', 'dagger': '†', 'daggerdbl': '‡', 'circumflex': 'ˆ',
    'perthousand': '‰', 'Scaron': 'Š', 'guilsinglleft': '‹', 'OE': 'Œ', 'Zcaron': 'Ž',
    'quotedblleft': '“', 'quotedblright': '”', 'bullet': '•', 'endash': '–', 'emdash': '—', 'tilde': '˜',
    'trademark': '™', 'scaron': 'š', 'guilsinglright': '›', 'oe': 'œ', 'zcaron': 'ž', 'Ydieresis': 'Ÿ',
    'fraction': '⁄', 'fi': 'ﬁ', 'fl': 'ﬂ', 'dotlessi': 'ı', 'Lslash': 'Ł', 'lslash': 'ł',
    'breve': '˘', 'dotaccent': '˙', 'ring': '˚', 'hungarumlaut': '˝', 'ogonek': '˛', 'caron': 'ˇ',
    'minus': '−', 'notequal': '≠', 'lessequal': '≤', 'greaterequal': '≥', 'infinity': '∞',
    'partialdiff': '∂', 'summation': '∑', 'product': '∏', 'pi': 'π', 'integral': '∫', 'Omega': 'Ω',
    'radical': '√', 'approxequal': '≈', 'Delta': '∆', 'lozenge': '◊', 'apple': '',
    'nbspace': ' ', 'sfthyphen': '­', 'uni00A0': ' ', 'ff': 'ﬀ', 'ffi': 'ﬃ',
    'ffl': 'ﬄ', 'dotlessj': 'ȷ', 'arrowright': '→', 'arrowleft': '←', 'arrowup': '↑',
    'arrowdown': '↓', 'checkmark': '✓', 'copyrightsans': '©', 'registersans': '®', 'trademarksans': '™',
}

# Letters are named by themselves.
NAMES.update({c: c for c in 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz'})
for name, char in NAMES.items():
    assert len(char) == 1, name

out = ['//! Generated by pdf/tools/make_encodings.py: don\'t edit by hand.', '']
win = []
for code in range(256):
    if code < 0x20:
        win.append(None)
    elif code < 0x80:
        win.append(chr(code))
    else:
        try:
            win.append(bytes([code]).decode('cp1252'))
        except UnicodeDecodeError:
            # PDF shows WinAnsi's gaps as bullets.
            win.append('•' if code in (0x81, 0x8D, 0x8F, 0x90, 0x9D) else None)
win[0xA0] = ' '
win[0xAD] = '-'
mac = [None] * 32 + [chr(c) for c in range(0x20, 0x7F)] + [None] + [bytes([c]).decode('mac_roman') for c in range(0x80, 0x100)]
standard = [None] * 256
for code in range(0x20, 0x7F):
    standard[code] = chr(code)
standard[0x27] = '’'
standard[0x60] = '‘'
for code, name in STANDARD_HIGH.items():
    standard[code] = NAMES[name]


def table(name, chars):
    items = ', '.join('0' if c is None else hex(ord(c)) for c in chars)
    return [f'/// {name}: each code\'s character (0: none).', f'pub static {name}: [u32; 256] = [{items}];', '']


out += table('WIN_ANSI', win) + table('MAC_ROMAN', mac) + table('STANDARD', standard)
# CFF's standard strings (its glyph names by number), from fontTools.
from fontTools.cffLib import cffStandardStrings  # noqa: E402

assert len(cffStandardStrings) == 391
out.append("/// CFF's 391 standard strings (Adobe Technical Note 5176, appendix A).")
out.append('pub static CFF_STANDARD_STRINGS: [&str; 391] = [')
for i in range(0, 391, 8):
    out.append('    ' + ', '.join(f'"{s}"' for s in cffStandardStrings[i:i + 8]) + ',')
out.append('];')
out.append('')

# Each encoding's glyph names: a character's name, preferring CFF's
# standard ones (Adobe's own names).
by_char = {}
for name, char in sorted(NAMES.items()):
    if char not in by_char or (name in cffStandardStrings and by_char[char] not in cffStandardStrings):
        by_char[char] = name
standard_names = [None] * 256
for code in range(0x20, 0x7F):
    standard_names[code] = by_char.get(standard[code])
standard_names[0x27] = 'quoteright'
standard_names[0x60] = 'quoteleft'
for code, name in STANDARD_HIGH.items():
    standard_names[code] = name


def names(label, chars):
    items = ', '.join(f'"{by_char.get(c, "") if c else ""}"' for c in chars)
    return [f'/// {label}: each code\'s glyph name ("": none).', f'pub static {label}: [&str; 256] = [{items}];', '']


out += names('WIN_ANSI_NAMES', win) + names('MAC_ROMAN_NAMES', mac)
out.append('/// StandardEncoding: each code\'s glyph name ("": none).')
out.append('pub static STANDARD_NAMES: [&str; 256] = [' + ', '.join(f'"{n or ""}"' for n in standard_names) + '];')
out.append('')
out.append('/// Adobe Glyph List names (the common ones), sorted, and their characters.')
out.append(f'pub static GLYPH_NAMES: [(&str, u32); {len(NAMES)}] = [')
for name in sorted(NAMES):
    out.append(f'    ("{name}", {hex(ord(NAMES[name]))}),')
out.append('];')
out.append('')
path =os.path.join(os.path.dirname(__file__), '..', 'src', 'encoding_tables.rs')
open(path, 'w', encoding='utf-8', newline='\n').write('\n'.join(out))
print(f'{len(NAMES)} names; tables -> {path}')
