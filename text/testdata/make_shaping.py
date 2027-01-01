# Makes shaping-ref.txt: HarfBuzz's shaping of a named list of words in
# each of Genesis's scripts, at two weights. tests/shaping.rs shapes the
# same words and compares glyph for glyph (glyph id, cluster, advance and
# offsets, in font units).
#
#   python text\testdata\make_shaping.py
#
# Each line: font file | weight | text | glyph@cluster:x_advance,x_offset,y_offset ...
# (in HarfBuzz's output order: left to right).

import os

import ftlib

HERE = os.path.dirname(os.path.abspath(__file__))
FONTS = os.path.join(HERE, "..", "..", "fonts", "noto")

WORDS = {
    "NotoSans.ttf": [
        "office", "affluent", "fjord", "Wave", "AVATAR", "Typography", "naïve", "café", "café",
        "Straße", "Q̃", "ﬁ", "Hello, World!", "Ελληνικά", "Кириллица", "tiếng Việt",
        "x̂ŷẑ", "ä́", "Ǆemal", "LT AV To Yo", "Ăắ ặ", "1/2 = 0.5", "“quotes” — dash",
        "fi fl ffi ffl", "Ťť ď ľ", "Ǻǻ", "o̶", "i̇́", "j́", "Ǿ",
        "The quick brown fox jumps over the lazy dog. Office affairs, “Wavy” AVENUE, 1st—2nd!",
    ],
    "NotoSans-Italic.ttf": ["office affluent", "Kerning AVATAR", "Typography", "café", "fjord"],
    "NotoSansMono.ttf": ["fi ffl ->", "0Oo1lI", "café", "ä́"],
    "NotoSansDevanagari.ttf": [
        "नमस्ते", "हिन्दी", "क्षत्रिय", "श्री", "द्वार", "प्रेम", "र्क", "कि", "कर्म", "ट्रक", "विद्या", "अर्ध",
        "स्त्री", "ज्ञान", "क़", "क़", "पढ़ाई", "संस्कृत", "हृदय", "क्र", "आँख", "दृष्टि", "शुद्ध", "धर्म",
        "ऋषि", "कृपया", "स्थ", "द्ध", "ह्म", "त्त", "ड्ड", "र्कि", "र्स्प", "क्‍ष", "क्‌ष", "रु", "रू",
        "हिंदी", "भारत", "मराठी", "पर्यावरण", "आर्य", "कार्य", "स्वास्थ्य", "उत्पत्ति",
        "हिन्दी भारत की राजभाषा है और विश्व में सबसे अधिक बोली जाने वाली भाषाओं में से एक है।",
        "सत्यमेव जयते। राष्ट्रपति, प्रधानमंत्री, न्यायालय, श्रद्धांजलि, द्विवेदी, ट्रेन, ड्राइवर, क्रिकेट।",
        "अा", "ऋतु", "ॐ नमः शिवाय", "०१२३४५६७८९",
    ],
    "NotoSansGurmukhi.ttf": [
        "ਪੰਜਾਬੀ", "ਗੁਰਮੁਖੀ", "ਸਤਿ ਸ੍ਰੀ ਅਕਾਲ", "ਕਿਰਪਾ", "ਪ੍ਰੇਮ", "ਸ੍ਵਰ", "ਖ਼ਬਰ", "ਧੰਨਵਾਦ", "ਬੱਚਾ", "ਕ੍ਰਿਪਾ",
        "ਦਿੱਲੀ", "ਸਿੱਖ", "ਲੁਧਿਆਣਾ", "ਅੰਮ੍ਰਿਤਸਰ", "ਹਿੰਦੀ", "ਜ਼ਿੰਦਗੀ", "ਗ੍ਰੰਥ", "ਪੁੱਤਰ", "ਖੁਸ਼ੀ", "ਪ੍ਹ", "ਚ੍ਯ",
        "ਗੁਰੂ ਗ੍ਰੰਥ ਸਾਹਿਬ", "ਵਾਹਿਗੁਰੂ", "ੳੁ", "ਉਂ", "ਇੱਕ",
        "ਪੰਜਾਬੀ ਭਾਸ਼ਾ ਪੰਜਾਬ ਦੀ ਮੁੱਖ ਬੋਲੀ ਹੈ ਅਤੇ ਇਹ ਗੁਰਮੁਖੀ ਲਿਪੀ ਵਿੱਚ ਲਿਖੀ ਜਾਂਦੀ ਹੈ।",
        "ਸ੍ਰੀ ਹਰਿਮੰਦਰ ਸਾਹਿਬ, ਅੰਮ੍ਰਿਤਸਰ। ਵਿਦਿਆਰਥੀ, ਪ੍ਰਧਾਨ ਮੰਤਰੀ, ਕਿਰਤ ਕਰੋ, ਵੰਡ ਛਕੋ, ਨਾਮ ਜਪੋ।",
        "੦੧੨੩੪੫੬੭੮੯", "ੴ",
    ],
    "NotoSansArabic.ttf": [
        "السلام عليكم", "العربية", "محمد", "الله", "لا", "بسم الله الرحمن الرحيم", "كتاب", "مرحبا", "شكرا",
        "مدرسة", "تَعَلَّمَ", "فِي", "قُرْآن", "لأن", "إسلام", "٠١٢٣", "زينب", "کتاب", "گل", "پاکستان", "اردو",
        "عام 2024", "سلامٌ", "ـبـ", "ﻻ", "ك‍ل",
        "اللغة العربية هي لغة رسمية في أكثر من عشرين دولة.",
        "اردو ایک خوبصورت زبان ہے",
        "بِسْمِ ٱللَّٰهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ",
    ],
}
WEIGHTS = [400, 700, 550]


def main():
    lines = [f"# HarfBuzz {ftlib.harfbuzz_version()}"]
    count = 0
    for name, words in WORDS.items():
        font = ftlib.HbFont(os.path.join(FONTS, name))
        for weight in WEIGHTS:
            font.set_weight(weight)
            for text in words:
                glyphs = font.shape(text)
                out = " ".join(f"{g}@{c}:{xa},{xo},{yo}" for g, c, xa, ya, xo, yo in glyphs)
                assert "|" not in text
                lines.append(f"{name}|{weight}|{text}|{out}")
                count += 1
    with open(os.path.join(HERE, "shaping-ref.txt"), "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    print(f"{count} shaped words from HarfBuzz {ftlib.harfbuzz_version()}")


main()
