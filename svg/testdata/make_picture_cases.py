# Makes the test cases with pictures in them (cases/image.svg and
# cases/pattern.svg): small PNG and JPEG pictures drawn with Pillow,
# embedded as data: URLs. (Pictures from other addresses aren't loaded;
# Chrome shows a broken-picture icon for them, which we don't copy.) Run it
# from anywhere:
#
#   python svg\testdata\make_picture_cases.py

import base64
import io
import os
import urllib.parse

from PIL import Image, ImageDraw

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "cases")


def data_url(image, kind="PNG", **options):
    out = io.BytesIO()
    image.save(out, kind, **options)
    mime = "image/png" if kind == "PNG" else "image/jpeg"
    return f"data:{mime};base64,{base64.b64encode(out.getvalue()).decode()}"


# A 12x8 picture: a gradient, a see-through corner, a half see-through dot.
small = Image.new("RGBA", (12, 8))
for y in range(8):
    for x in range(12):
        small.putpixel((x, y), (x * 21, y * 32, 200 - x * 10, 255))
draw = ImageDraw.Draw(small)
draw.rectangle((9, 0, 11, 2), fill=(0, 0, 0, 0))
draw.point((3, 5), fill=(255, 255, 0, 128))
png = data_url(small)
# A photo-like JPEG.
photo = Image.new("RGB", (16, 16))
for y in range(16):
    for x in range(16):
        photo.putpixel((x, y), (x * 16, 128, y * 16))
jpeg = data_url(photo, "JPEG", quality=90)
# A big checkerboard, to be drawn small.
checker = Image.new("RGB", (64, 64))
for y in range(64):
    for x in range(64):
        checker.putpixel((x, y), (255, 255, 255) if (x // 2 + y // 2) % 2 else (20, 40, 160))
big = data_url(checker)
nested = "data:image/svg+xml," + urllib.parse.quote(
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle cx="5" cy="5" r="4" fill="#c33"/><rect x="1" y="1" width="3" height="3" fill="#36c"/></svg>'
)

with open(os.path.join(HERE, "image.svg"), "w", encoding="utf-8", newline="\n") as f:
    f.write(f"""<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="240" height="160">
  <image x="5" y="5" href="{png}"/>
  <image x="25" y="5" width="48" height="32" href="{png}"/>
  <image x="80" y="5" width="48" height="32" href="{png}" style="image-rendering: pixelated"/>
  <rect x="135" y="5" width="60" height="30" fill="#eee"/>
  <image x="135" y="5" width="60" height="30" href="{png}" preserveAspectRatio="xMaxYMid meet"/>
  <rect x="200" y="5" width="30" height="40" fill="#eee"/>
  <image x="200" y="5" width="30" height="40" xlink:href="{png}" preserveAspectRatio="xMidYMid slice"/>
  <image x="5" y="50" width="60" height="20" href="{png}" preserveAspectRatio="none" opacity="0.5"/>
  <image x="80" y="50" width="32" height="32" href="{jpeg}"/>
  <image x="0" y="0" width="24" height="16" href="{png}" transform="translate(150 60) rotate(20)"/>
  <image x="5" y="85" width="16" height="16" href="{big}"/>
  <image x="30" y="85" width="40" height="40" href="{nested}"/>
  <image x="80" y="90" width="60" height="60" href="{nested}" preserveAspectRatio="xMinYMin meet" clip-path="url(#c)"/>
  <clipPath id="c"><circle cx="110" cy="120" r="28"/></clipPath>
</svg>
""")

with open(os.path.join(HERE, "pattern.svg"), "w", encoding="utf-8", newline="\n") as f:
    f.write(f"""<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="240" height="170">
  <defs>
    <pattern id="checks" width="10" height="10" patternUnits="userSpaceOnUse"><rect width="5" height="5" fill="#c33"/><rect x="5" y="5" width="5" height="5" fill="#c33"/></pattern>
    <pattern id="dots" width=".25" height=".5"><circle cx="6" cy="6" r="4" fill="#36c"/></pattern>
    <pattern id="content" width=".5" height=".5" patternContentUnits="objectBoundingBox"><rect width=".25" height=".25" fill="#3a3"/><circle cx=".375" cy=".375" r=".1" fill="#a3a"/></pattern>
    <pattern id="view" width="20" height="16" patternUnits="userSpaceOnUse" viewBox="0 0 4 4"><path d="M0 4 L2 0 L4 4 Z" fill="#fa0"/></pattern>
    <pattern id="turned" href="#checks" patternTransform="rotate(30)"/>
    <pattern id="figma" patternContentUnits="objectBoundingBox" width="1" height="1"><use xlink:href="#picture" transform="scale(0.0833333 0.125)"/></pattern>
    <image id="picture" width="12" height="8" xlink:href="{png}"/>
  </defs>
  <rect x="5" y="5" width="70" height="50" fill="url(#checks)"/>
  <circle cx="115" cy="30" r="25" fill="url(#checks)" stroke="#000"/>
  <rect x="150" y="5" width="85" height="50" fill="url(#dots)"/>
  <rect x="5" y="65" width="70" height="45" fill="url(#content)"/>
  <ellipse cx="115" cy="88" rx="32" ry="22" fill="url(#view)"/>
  <rect x="155" y="65" width="80" height="45" fill="url(#turned)" opacity=".8"/>
  <rect x="5" y="120" width="72" height="45" fill="url(#figma)"/>
  <rect x="90" y="125" width="60" height="35" fill="none" stroke="url(#checks)" stroke-width="8"/>
  <rect x="165" y="120" width="65" height="45" fill="url(#missing) #888"/>
</svg>
""")
print("made image.svg and pattern.svg")
