# Noto fonts

Genesis's fonts: Google's Noto, under the SIL Open Font License 1.1 (the
`OFL-*.txt` files beside them, one per Noto project). The build copies this
folder to `genesis\fonts` on the boot drive (`run.ps1`), where programs read
the fonts with the `genesis-text` crate (`text/`).

They're the "slim" variable fonts: one file per script with a weight axis
from 400 (regular) to 700 (bold), so any weight in between draws as itself
and lighter or heavier ones stop at the ends. (The full variable fonts also
have weights 100 to 900 and a width axis, at about 6.5 MB for the six.)

| File here | Original name | Bytes | What |
|---|---|---|---|
| `NotoSans.ttf` | `NotoSans[wght].ttf` | 712,460 | Latin, Greek, Cyrillic, upright |
| `NotoSans-Italic.ttf` | `NotoSans-Italic[wght].ttf` | 739,728 | The same, italic |
| `NotoSansMono.ttf` | `NotoSansMono[wght].ttf` | 569,204 | Monospaced |
| `NotoSansDevanagari.ttf` | `NotoSansDevanagari[wght].ttf` | 275,904 | Devanagari (Hindi, Marathi, Nepali, Sanskrit) |
| `NotoSansGurmukhi.ttf` | `NotoSansGurmukhi[wght].ttf` | 47,780 | Gurmukhi (Punjabi) |
| `NotoSansArabic.ttf` | `NotoSansArabic[wght].ttf` | 239,324 | Arabic (Arabic, Persian, Urdu) |

Downloaded on 1 December 2026 from Google's Noto repository on GitHub, at
commit `7a35fe3411ec512a8a0ed9f9e7ace74a24ea3444` of
notofonts/notofonts.github.io:

    https://raw.githubusercontent.com/notofonts/notofonts.github.io/7a35fe3411ec512a8a0ed9f9e7ace74a24ea3444/fonts/<Family>/unhinted/slim-variable-ttf/<original name>

Each file's git blob ID matched the one GitHub lists for it.

| File | SHA-256 | Git blob |
|---|---|---|
| `NotoSans.ttf` | `fb53504de62e767a54695416123d68d67f71c9b69722175184ad56e7dd13547b` | `18e7353a93fda415c8690d5d9028189be16cc305` |
| `NotoSans-Italic.ttf` | `28602f4b032ed8f5d91445e830585f34aba54ff9d3ac3e58c0b8834f3d6ae684` | `186383a160d7821e5b9ccb03df9981b819085ce9` |
| `NotoSansMono.ttf` | `3c874b97ce11dc54de004c81df02c8f0974033ed1b113377130cbdd71d478f11` | `acd28ca17dd3f3ba3424614bd87cccec53fdee62` |
| `NotoSansDevanagari.ttf` | `bf99bf762743ff3259e73196852520ab0ffe8d384238bff3e4806a84b981e972` | `e5cb192d1cf6b7b451794af7cd99d0629b8861ab` |
| `NotoSansGurmukhi.ttf` | `8a3096ee2166f6383501e2df7b368fce88cfa4068c8d75bcb6af07da353a00ea` | `be235e8f395de9e4ec06d1db1cbab3c0aa70a3b6` |
| `NotoSansArabic.ttf` | `3fae4d7239d1faa55b234bda8091019a5251ff79df40d5e29367d84bed2a8138` | `6064e44e795b73483a3e728247730b6e12dd7886` |

The licences come from each project's own repository (`OFL.txt` on the main
branch of notofonts/latin-greek-cyrillic, devanagari, gurmukhi and arabic).

They aren't on Genesis's signed list (which holds the kernel and the
programs): like the desktop's pictures, they're data, and a damaged font
draws wrongly without harming anything.
