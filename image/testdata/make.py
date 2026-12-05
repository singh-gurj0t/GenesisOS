# Makes the decoders' test pictures, and what each should decode to.
#
# Draws one small picture (odd sizes, gradients, shapes, see-through parts),
# saves it in the PNG, JPEG and GIF variants Genesis must read, and next to
# each writes Pillow's own decoding of it as raw RGBA (".rgba"), which the
# tests compare against. Run it from anywhere:
#
#   python image\testdata\make.py

import os

from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
WIDTH, HEIGHT = 61, 37


def picture():
    image = Image.new("RGBA", (WIDTH, HEIGHT))
    pixels = image.load()
    for y in range(HEIGHT):
        for x in range(WIDTH):
            pixels[x, y] = (x * 255 // (WIDTH - 1), y * 255 // (HEIGHT - 1), (x * 7 + y * 13) % 256, 255)
    draw = ImageDraw.Draw(image)
    draw.ellipse((8, 6, 30, 28), fill=(240, 120, 30, 255))
    draw.rectangle((36, 4, 56, 20), fill=(20, 60, 200, 128))
    draw.line((0, 36, 60, 0), fill=(255, 255, 255, 255), width=2)
    draw.rectangle((40, 26, 58, 34), fill=(0, 0, 0, 0))
    return image


def save(image, name, **options):
    path = os.path.join(HERE, name)
    image.save(path, **options)
    decoded = Image.open(path).convert("RGBA")
    assert decoded.size == (WIDTH, HEIGHT)
    with open(path + ".rgba", "wb") as f:
        f.write(decoded.tobytes())


source = picture()
rgb = source.convert("RGB")

# PNG: every colour type, bit depths, and interlaced.
save(source, "rgba.png")
save(rgb, "rgb-interlaced.png", interlace=1)
save(source.convert("LA"), "gray-alpha.png")
save(rgb.convert("L"), "gray.png")
save(rgb.convert("L").point(lambda v: 255 if v > 110 else 0).convert("1"), "gray1.png")
# 16-bit grey, at full range. (Pillow clips 16-bit grey to 255 rather than
# scaling it when converting, so its expected pixels are written here.)
gray = rgb.convert("L")
wide = Image.new("I;16", (WIDTH, HEIGHT))
wide.putdata([v * 257 for v in gray.get_flattened_data()])
wide.save(os.path.join(HERE, "gray16.png"))
with open(os.path.join(HERE, "gray16.png.rgba"), "wb") as f:
    f.write(bytes(b for v in gray.get_flattened_data() for b in (v, v, v, 255)))
palette = source.convert("RGB").quantize(colors=40)
palette.info["transparency"] = 0
save(palette, "palette.png", transparency=0)
save(rgb.quantize(colors=12), "palette4.png", bits=4)

# JPEG: baseline at 4:2:0 and 4:4:4, grey, with restart markers, and
# progressive.
save(rgb, "baseline.jpg", quality=92)
save(rgb, "baseline444.jpg", quality=92, subsampling=0)
save(rgb.convert("L"), "gray.jpg", quality=92)
save(rgb, "restarts.jpg", quality=90, restart_marker_blocks=3)
save(rgb, "progressive.jpg", quality=92, progressive=True)
save(rgb, "progressive444.jpg", quality=95, progressive=True, subsampling=0)

# GIF: plain, and interlaced with a see-through colour.
save(rgb.quantize(colors=64), "plain.gif", interlace=False)
gif = source.convert("RGB").quantize(colors=32)
save(gif, "interlaced.gif", interlace=True, transparency=gif.getpixel((45, 30)))

print("made", len([n for n in os.listdir(HERE) if n.endswith(".rgba")]), "test pictures")
