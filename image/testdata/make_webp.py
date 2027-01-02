# Makes the WebP decoder's test pictures, and what each should decode to.
#
# Pillow (libwebp) makes most of them: lossy at several sizes (odd ones
# too), qualities and methods; with alpha; lossless with the transforms and
# palettes libwebp picks; and animations. Pillow can't choose VP8's loop
# filter, sharpness, partitions or segment modes, so a small VP8 writer here
# (a boolean encoder and RFC 6386's syntax) makes key frames that use every
# one of them, with every prediction mode, from random modes and
# coefficients: they look like noise, but libwebp decodes them like any
# other. Alpha chunks of each kind (raw or compressed, with each filter) and
# animations with every blend and dispose combination are put together by
# hand from Pillow's pictures.
#
# Next to each file, Pillow's own decoding of it is saved as a PNG
# (`name.webp.png`; an animation's frames stacked top to bottom), and
# `manifest.txt` lists the files (with each animation's frame durations).
# Run it from anywhere:
#
#   python image\testdata\make_webp.py

import io
import os
import random
import struct

from PIL import Image, ImageDraw, features

assert features.check("webp"), "Pillow was built without WebP"

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "webp")
os.makedirs(HERE, exist_ok=True)
manifest = []


def reference(name, data):
    """Saves a file and Pillow's decoding of it; returns that decoding."""
    path = os.path.join(HERE, name)
    with open(path, "wb") as f:
        f.write(data)
    image = Image.open(path)
    frames, durations = [], []
    for i in range(getattr(image, "n_frames", 1)):
        image.seek(i)
        frames.append(image.convert("RGBA"))
        durations.append(image.info.get("duration", 0))
    stacked = Image.new("RGBA", (frames[0].width, frames[0].height * len(frames)))
    for i, frame in enumerate(frames):
        stacked.paste(frame, (0, i * frame.height))
    stacked.save(path + ".png", optimize=True)
    if len(frames) > 1 or getattr(image, "is_animated", False):
        manifest.append(f"animation {name} {','.join(str(d) for d in durations)}")
    else:
        manifest.append(f"still {name}")
    return frames


def encode(image, **options):
    out = io.BytesIO()
    image.save(out, "WEBP", **options)
    return out.getvalue()


def save(image, name, **options):
    return reference(name, encode(image, **options))


# ---------------------------------------------------------------------------
# Pictures.


def drawing(width, height, alpha=True):
    """Gradients, shapes, a see-through hole and a half see-through box."""
    image = Image.new("RGBA", (width, height))
    pixels = image.load()
    for y in range(height):
        for x in range(width):
            pixels[x, y] = (x * 255 // max(1, width - 1), y * 255 // max(1, height - 1), (x * 7 + y * 13) % 256, 255)
    if width >= 8 and height >= 8:
        draw = ImageDraw.Draw(image)
        draw.ellipse((width // 8, height // 6, width // 2, height * 3 // 4), fill=(240, 120, 30, 255))
        draw.rectangle((width * 6 // 10, height // 10, width * 9 // 10, height // 2), fill=(20, 60, 200, 128))
        draw.line((0, height - 1, width - 1, 0), fill=(255, 255, 255, 255), width=2)
        draw.rectangle((width * 2 // 3, height * 7 // 10, width - 3, height - 3), fill=(0, 0, 0, 0))
    elif alpha:
        image.putpixel((0, 0), (10, 200, 30, 90))
    return image if alpha else image.convert("RGB")


def photo(width, height, seed=1):
    """Something like a photograph: smooth noise at several scales, light
    falling across it, and fine grain."""
    rng = random.Random(seed)
    image = Image.new("RGB", (width, height))
    for scale, strength in ((64, 90), (16, 40), (4, 18)):
        small = Image.new("RGB", (max(2, width // scale + 2), max(2, height // scale + 2)))
        small.putdata([tuple(rng.randrange(256) for _ in range(3)) for _ in range(small.width * small.height)])
        layer = small.resize((width, height), Image.BICUBIC)
        image = Image.blend(image, layer, strength / 160)
    draw = ImageDraw.Draw(image)
    for _ in range(6):
        x, y, r = rng.randrange(width), rng.randrange(height), rng.randrange(4, max(5, width // 6))
        draw.ellipse((x - r, y - r, x + r, y + r), fill=tuple(rng.randrange(256) for _ in range(3)))
    pixels = image.load()
    for y in range(height):
        for x in range(width):
            light = 0.6 + 0.4 * x / width
            grain = rng.randrange(-6, 7)
            pixels[x, y] = tuple(max(0, min(255, int(c * light) + grain)) for c in pixels[x, y])
    return image


def noise(width, height, seed):
    rng = random.Random(seed)
    image = Image.new("RGBA", (width, height))
    image.putdata([(rng.randrange(256), rng.randrange(256), rng.randrange(256), rng.choice((0, 128, 255))) for _ in range(width * height)])
    return image


# ---------------------------------------------------------------------------
# Lossy, from Pillow: the default filter (normal), one partition, four
# segments, at many sizes and qualities.

for width, height in ((1, 1), (2, 3), (15, 17), (16, 16), (17, 15), (61, 37), (130, 67), (200, 24)):
    save(drawing(width, height, alpha=False), f"lossy-{width}x{height}.webp", quality=75)
for quality in (0, 20, 50, 90, 100):
    save(photo(96, 72, seed=quality), f"lossy-q{quality}.webp", quality=quality)
for method in (0, 3, 6):
    save(photo(80, 48, seed=10 + method), f"lossy-m{method}.webp", quality=60, method=method)
save(photo(192, 144, seed=7), "lossy-photo.webp", quality=80)

# Lossy with alpha: alpha compressed losslessly (libwebp picks a filter),
# and with fewer alpha levels (alpha_quality below 100).
save(drawing(61, 37), "alpha-61x37.webp", quality=80)
save(drawing(33, 9), "alpha-33x9.webp", quality=50, method=6)
save(drawing(61, 37), "alpha-quality30.webp", quality=80, alpha_quality=30)
save(drawing(130, 67), "alpha-exact.webp", quality=90, exact=True)

# ---------------------------------------------------------------------------
# Lossless: libwebp's transforms (prediction, colour transform, subtract
# green), colour caches and code groups, and palettes of each width.

for method in (0, 2, 4, 6):
    save(drawing(61, 37), f"lossless-m{method}.webp", lossless=True, method=method)
save(drawing(61, 37), "lossless-q0.webp", lossless=True, quality=0)
save(drawing(61, 37), "lossless-exact.webp", lossless=True, exact=True)
save(drawing(1, 1), "lossless-1x1.webp", lossless=True)
save(drawing(1, 50), "lossless-1x50.webp", lossless=True)
save(drawing(50, 1), "lossless-50x1.webp", lossless=True)
# Bigger pictures get several groups of codes (an "entropy image").
save(photo(80, 60, seed=3), "lossless-photo.webp", lossless=True, method=4, quality=0)
save(photo(128, 96, seed=4), "lossless-photo-big.webp", lossless=True, method=4, quality=50)
save(noise(96, 64, seed=5), "lossless-noise.webp", lossless=True)
for colors in (2, 3, 4, 11, 16, 17, 200):
    rgb = drawing(57, 23, alpha=False).quantize(colors=colors).convert("RGB")
    save(rgb, f"lossless-palette{colors}.webp", lossless=True)
transparent = drawing(57, 23).quantize(colors=7, method=Image.Quantize.FASTOCTREE).convert("RGBA")
save(transparent, "lossless-palette-alpha.webp", lossless=True)

# ---------------------------------------------------------------------------
# Alpha chunks by hand: raw or VP8L-compressed, with each filter, beside a
# lossy picture from Pillow.


def chunk(name, data):
    return name + struct.pack("<I", len(data)) + data + (b"\0" if len(data) & 1 else b"")


def riff(chunks):
    body = b"WEBP" + b"".join(chunks)
    return b"RIFF" + struct.pack("<I", len(body)) + body


def chunks_of(data):
    """A WebP file's chunks, as (name, data)."""
    at, found = 12, []
    while at + 8 <= len(data):
        name, size = data[at : at + 4], struct.unpack("<I", data[at + 4 : at + 8])[0]
        found.append((name, data[at + 8 : at + 8 + size]))
        at += 8 + size + (size & 1)
    return found


def vp8x(width, height, alpha=False, animation=False):
    flags = (0x10 if alpha else 0) | (0x02 if animation else 0)
    return chunk(b"VP8X", bytes([flags, 0, 0, 0]) + struct.pack("<I", width - 1)[:3] + struct.pack("<I", height - 1)[:3])


def filtered(alpha, width, height, method):
    """Alpha values as the differences the filter stores."""
    out = bytearray(len(alpha))
    at = lambda x, y: alpha[y * width + x]
    for y in range(height):
        for x in range(width):
            if x == 0 and y == 0:
                prediction = 0
            elif y == 0:
                prediction = at(x - 1, 0)
            elif x == 0:
                prediction = at(0, y - 1)
            elif method == 1:
                prediction = at(x - 1, y)
            elif method == 2:
                prediction = at(x, y - 1)
            else:
                prediction = max(0, min(255, at(x - 1, y) + at(x, y - 1) - at(x - 1, y - 1)))
            out[y * width + x] = (at(x, y) - prediction) & 255 if method else at(x, y)
    return bytes(out)


source = drawing(45, 29)
alpha_values = bytes(source.getchannel("A").tobytes())
alpha_values = bytes((a + x * 3) & 255 if a else 0 for x, a in enumerate(alpha_values))
lossy_body = dict(chunks_of(encode(source.convert("RGB"), quality=70)))[b"VP8 "]
for method in range(4):
    stored = filtered(alpha_values, 45, 29, method)
    raw = bytes([method << 2]) + stored
    reference(f"alph-raw-filter{method}.webp", riff([vp8x(45, 29, alpha=True), chunk(b"ALPH", raw), chunk(b"VP8 ", lossy_body)]))
    # A VP8L stream without its header, green holding the values.
    green = Image.frombytes("L", (45, 29), stored)
    zero = Image.new("L", (45, 29))
    lossless = dict(chunks_of(encode(Image.merge("RGB", (zero, green, zero)), lossless=True)))[b"VP8L"]
    compressed = bytes([1 | method << 2 | (1 << 4 if method == 3 else 0)]) + lossless[5:]
    reference(f"alph-lossless-filter{method}.webp", riff([vp8x(45, 29, alpha=True), chunk(b"ALPH", compressed), chunk(b"VP8 ", lossy_body)]))

# ---------------------------------------------------------------------------
# Animations: Pillow's (which crops frames and picks blending and disposal
# itself), and by hand with every combination.

frames = [drawing(64, 40)]
for i in range(1, 5):
    frame = frames[-1].copy()
    ImageDraw.Draw(frame).ellipse((i * 9, 4, i * 9 + 14, 18), fill=(255, 255 - 40 * i, 40 * i, 200))
    ImageDraw.Draw(frame).rectangle((2, 30, 6 + i * 6, 36), fill=(0, 0, 0, 0))
    frames.append(frame)
reference("anim-lossless.webp", encode(frames[0], save_all=True, append_images=frames[1:], duration=[80, 120, 100, 60, 200], loop=0, lossless=True))
reference("anim-lossy.webp", encode(frames[0], save_all=True, append_images=frames[1:], duration=100, loop=3, quality=70))
reference("anim-mixed.webp", encode(frames[0], save_all=True, append_images=frames[1:], duration=50, allow_mixed=True, kmin=2, kmax=3, quality=60))
reference("anim-opaque.webp", encode(frames[0].convert("RGB"), save_all=True, append_images=[f.convert("RGB") for f in frames[1:]], duration=70, minimize_size=True, quality=80))


def frame_chunk(x, y, picture, duration, blend, dispose, lossless):
    if lossless:
        body = chunk(b"VP8L", dict(chunks_of(encode(picture, lossless=True)))[b"VP8L"])
    else:
        found = dict(chunks_of(encode(picture, quality=75, alpha_quality=100)))
        body = (chunk(b"ALPH", found[b"ALPH"]) if b"ALPH" in found else b"") + chunk(b"VP8 ", found[b"VP8 "])
    header = struct.pack("<I", x // 2)[:3] + struct.pack("<I", y // 2)[:3]
    header += struct.pack("<I", picture.width - 1)[:3] + struct.pack("<I", picture.height - 1)[:3]
    header += struct.pack("<I", duration)[:3] + bytes([(0 if blend else 2) | (1 if dispose else 0)])
    return chunk(b"ANMF", header + body)


def sprite(width, height, color, seed):
    rng = random.Random(seed)
    image = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    draw.ellipse((0, 0, width - 1, height - 1), fill=color)
    for _ in range(3):
        x, y = rng.randrange(width), rng.randrange(height)
        draw.rectangle((x, y, x + 3, y + 2), fill=(rng.randrange(256), rng.randrange(256), rng.randrange(256), rng.choice((60, 255))))
    return image


for lossless in (True, False):
    kind = "lossless" if lossless else "lossy"
    canvas_w, canvas_h = 50, 36
    parts = [vp8x(canvas_w, canvas_h, alpha=True, animation=True), chunk(b"ANIM", bytes([10, 20, 30, 255]) + struct.pack("<H", 2))]
    # A full background frame, then sprites with every blend and dispose
    # combination, overlapping each other.
    parts.append(frame_chunk(0, 0, drawing(canvas_w, canvas_h), 40, True, False, lossless))
    places = [(4, 2), (10, 8), (20, 4), (26, 14), (14, 20), (30, 10), (2, 18), (36, 22)]
    for i, (x, y) in enumerate(places):
        blend, dispose = i % 2 == 0, i // 2 % 2 == 1
        parts.append(frame_chunk(x, y, sprite(14, 12, (200, 40 * i, 255 - 30 * i, 120 + 15 * i), i), 30 + i, blend, dispose, lossless))
    # A full frame that replaces everything, then one more blended.
    parts.append(frame_chunk(0, 0, drawing(canvas_w, canvas_h, alpha=False).convert("RGBA"), 90, False, True, lossless))
    parts.append(frame_chunk(8, 6, sprite(20, 16, (40, 200, 90, 160), 99), 60, True, False, lossless))
    reference(f"anim-combinations-{kind}.webp", riff(parts))

# ---------------------------------------------------------------------------
# VP8 key frames written here, for the loop filters, sharpness, partitions
# and segment modes Pillow doesn't choose.


class BoolEncoder:
    """RFC 6386, section 7.3."""

    def __init__(self):
        self.out, self.range, self.bottom, self.bit_count = bytearray(), 255, 0, 24

    def carry(self):
        at = len(self.out) - 1
        while self.out[at] == 255:
            self.out[at] = 0
            at -= 1
        self.out[at] += 1

    def put(self, probability, bit):
        split = 1 + (((self.range - 1) * probability) >> 8)
        if bit:
            self.bottom += split
            self.range -= split
        else:
            self.range = split
        while self.range < 128:
            self.range <<= 1
            if self.bottom & (1 << 31):
                self.carry()
            self.bottom = (self.bottom << 1) & 0xFFFFFFFF
            self.bit_count -= 1
            if self.bit_count == 0:
                self.out.append(self.bottom >> 24)
                self.bottom &= (1 << 24) - 1
                self.bit_count = 8

    def literal(self, value, bits):
        for i in reversed(range(bits)):
            self.put(128, value >> i & 1)

    def signed(self, value, bits):
        self.literal(abs(value), bits)
        self.put(128, value < 0)

    def optional(self, value, bits):
        self.put(128, value is not None)
        if value is not None:
            self.signed(value, bits)

    def finish(self):
        c, v = self.bit_count, self.bottom
        if v & (1 << (32 - c)):
            self.carry()
        v = (v << (c & 7)) & 0xFFFFFFFF
        for _ in range(c >> 3):
            v = (v << 8) & 0xFFFFFFFF
        for _ in range(4):
            self.out.append(v >> 24)
            v = (v << 8) & 0xFFFFFFFF
        # Zeros after the end, which decoders would read anyway, keep
        # libwebp from reporting the data as cut short.
        return bytes(self.out) + bytes(8)


def rfc_tables():
    """The default and update coefficient probabilities, read from the
    decoder's own copy of RFC 6386's tables."""
    text = open(os.path.join(os.path.dirname(HERE), "..", "src", "webp", "tables.rs"), encoding="utf-8").read()

    def numbers(name):
        start = text.index("= [", text.index(f"pub const {name}"))
        body = text[start : text.index("];", start)]
        return [int(n) for n in __import__("re").findall(r"\d+", body)]

    def shape(values):
        return [[[values[((t * 8 + b) * 3 + c) * 11 : ((t * 8 + b) * 3 + c) * 11 + 11] for c in range(3)] for b in range(8)] for t in range(4)]

    modes = numbers("SUBBLOCK_MODE_PROBABILITIES")
    return shape(numbers("COEFFICIENT_PROBABILITIES")), shape(numbers("UPDATE_PROBABILITIES")), [
        [modes[(a * 10 + l) * 9 : (a * 10 + l) * 9 + 9] for l in range(10)] for a in range(10)
    ]


DEFAULT_PROBABILITIES, UPDATE_PROBABILITIES, SUBBLOCK_PROBABILITIES = rfc_tables()
SUBBLOCK_TREE = [0, 2, -1, 4, -2, 6, 8, 12, -3, 10, -5, -6, -4, 14, -7, 16, -8, -9]
BANDS = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7]
CATEGORIES = [[173, 148, 140], [176, 155, 140, 135], [180, 157, 141, 134, 130], [254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]]
DC_TABLE = [int(n) for n in __import__("re").findall(r"\d+", open(os.path.join(os.path.dirname(HERE), "..", "src", "webp", "tables.rs"), encoding="utf-8").read().split("pub const DC_TABLE")[1].split("];")[0].split("= [")[1])]
AC_TABLE = [int(n) for n in __import__("re").findall(r"\d+", open(os.path.join(os.path.dirname(HERE), "..", "src", "webp", "tables.rs"), encoding="utf-8").read().split("pub const AC_TABLE")[1].split("];")[0].split("= [")[1])]


def put_tree(encoder, tree, probabilities, leaf):
    """Writes `leaf` with a tree whose leaves are stored negated."""

    def path(at):
        for bit in (0, 1):
            nxt = tree[at + bit]
            if nxt <= 0 and -nxt == leaf:
                return [(at, bit)]
            if nxt > 0:
                rest = path(nxt)
                if rest:
                    return [(at, bit)] + rest
        return None

    for at, bit in path(0):
        encoder.put(probabilities[at >> 1], bit)


def put_large(encoder, p, value):
    if value <= 4:
        encoder.put(p[3], 0)
        if value == 2:
            encoder.put(p[4], 0)
        else:
            encoder.put(p[4], 1)
            encoder.put(p[5], value - 3)
    else:
        encoder.put(p[3], 1)
        if value <= 10:
            encoder.put(p[6], 0)
            if value <= 6:
                encoder.put(p[7], 0)
                encoder.put(159, value - 5)
            else:
                encoder.put(p[7], 1)
                extra = value - 7
                encoder.put(165, extra >> 1)
                encoder.put(145, extra & 1)
        else:
            encoder.put(p[6], 1)
            category = 0 if value <= 18 else 1 if value <= 34 else 2 if value <= 66 else 3
            encoder.put(p[8], category >> 1)
            encoder.put(p[9 + (category >> 1)], category & 1)
            extra = value - (3 + (8 << category))
            bits = CATEGORIES[category]
            for i, probability in enumerate(bits):
                encoder.put(probability, extra >> (len(bits) - 1 - i) & 1)


def put_block(encoder, probabilities, context, values, first):
    """Writes a block's coefficients (by zigzag position); returns the
    position after the last one, as the decoder does."""
    nonzero = [n for n in range(first, 16) if values[n]]
    p = probabilities[BANDS[first]][context]
    if not nonzero:
        encoder.put(p[0], 0)
        return first
    last, n = nonzero[-1], first
    while True:
        encoder.put(p[0], 1)
        while values[n] == 0:
            encoder.put(p[1], 0)
            n += 1
            p = probabilities[BANDS[n]][0]
        encoder.put(p[1], 1)
        value = abs(values[n])
        if value == 1:
            encoder.put(p[2], 0)
            context = 1
        else:
            encoder.put(p[2], 1)
            put_large(encoder, p, value)
            context = 2
        encoder.put(128, values[n] < 0)
        n += 1
        if n == 16:
            return 16
        p = probabilities[BANDS[n]][context]
        if n > last:
            encoder.put(p[0], 0)
            return n


def random_block(rng, first, step, limit=2047):
    """Random coefficients, mostly small, kept within the range real
    pictures give once dequantized (`step` apart)."""
    values = [0] * 16
    if rng.random() < 0.35:
        return values
    count = rng.choice((1, 1, 2, 3, 5, 8, 16))
    for _ in range(count):
        n = rng.randrange(first, 16) if rng.random() < 0.5 else min(15, first + rng.randrange(3))
        size = rng.choice((1, 1, 1, 2, 3, 4, 5, 7, 9, 12, 20, 40, 80, 300, 1000))
        size = max(1, min(size, limit // step))
        values[n] = size if rng.random() < 0.5 else -size
    return values


def vp8_frame(width, height, seed, *, simple=False, level=20, sharpness=0, partitions=1, segments=None, absolute=False,
              update_map=True, deltas=None, quantizer=40, quant_deltas=(None,) * 5, skip=True, updates=0.1, subblocks=0.5, scale=0):
    rng = random.Random(seed)
    header = BoolEncoder()
    header.put(128, 0)  # colour space
    header.put(128, 0)  # clamping
    header.put(128, segments is not None)
    segment_probabilities = [255, 255, 255]
    if segments is not None:
        header.put(128, update_map)
        header.put(128, 1)  # segment data follows
        header.put(128, absolute)
        for q, _ in segments:
            header.optional(q, 7)
        for _, f in segments:
            header.optional(f, 6)
        if update_map:
            segment_probabilities = [rng.randrange(1, 256) for _ in range(3)]
            for p in segment_probabilities:
                header.put(128, 1)
                header.literal(p, 8)
    header.put(128, simple)
    header.literal(level, 6)
    header.literal(sharpness, 3)
    header.put(128, deltas is not None)
    if deltas is not None:
        header.put(128, 1)
        for delta in deltas:
            header.optional(delta, 6)
    header.literal({1: 0, 2: 1, 4: 2, 8: 3}[partitions], 2)
    header.literal(quantizer, 7)
    for delta in quant_deltas:
        header.optional(delta, 4)
    header.put(128, 0)  # refresh entropy probabilities
    probabilities = [[[list(c) for c in b] for b in t] for t in DEFAULT_PROBABILITIES]
    for t in range(4):
        for b in range(8):
            for c in range(3):
                for n in range(11):
                    update = rng.random() < updates
                    header.put(UPDATE_PROBABILITIES[t][b][c][n], update)
                    if update:
                        probabilities[t][b][c][n] = rng.randrange(1, 256)
                        header.literal(probabilities[t][b][c][n], 8)
    skip_probability = rng.randrange(1, 256)
    header.put(128, skip)
    if skip:
        header.literal(skip_probability, 8)

    # Each segment's quantizer steps (to keep coefficients realistic).
    def steps(segment):
        q = quantizer
        if segments is not None:
            q = segments[segment][0] or 0
            if not absolute:
                q += quantizer
        d = [x or 0 for x in quant_deltas]
        clamp = lambda v, top=127: max(0, min(top, v))
        return (max(DC_TABLE[clamp(q + d[0])], AC_TABLE[clamp(q)]), max(DC_TABLE[clamp(q + d[1])] * 2, AC_TABLE[clamp(q + d[2])] * 155 // 100),
                max(DC_TABLE[clamp(q + d[3], 117)], AC_TABLE[clamp(q + d[4])]))

    tokens = [BoolEncoder() for _ in range(partitions)]
    mbs_wide, mbs_high = (width + 15) // 16, (height + 15) // 16
    top_modes = [[0] * 4 for _ in range(mbs_wide)]
    top_nonzero, top_nonzero_dc = [0] * mbs_wide, [0] * mbs_wide
    for mb_y in range(mbs_high):
        left_modes, left_nonzero, left_nonzero_dc = [0] * 4, 0, 0
        encoder = tokens[mb_y % partitions]
        for mb_x in range(mbs_wide):
            segment = rng.randrange(4) if segments is not None and update_map else 0
            if segments is not None and update_map:
                if segment < 2:
                    header.put(segment_probabilities[0], 0)
                    header.put(segment_probabilities[1], segment)
                else:
                    header.put(segment_probabilities[0], 1)
                    header.put(segment_probabilities[2], segment - 2)
            skipped = skip and rng.random() < 0.2
            if skip:
                header.put(skip_probability, skipped)
            is_subblocks = rng.random() < subblocks
            header.put(145, not is_subblocks)
            if not is_subblocks:
                mode = rng.randrange(4)  # DC, TM, V, H
                if mode in (0, 2):
                    header.put(156, 0)
                    header.put(163, mode == 2)
                else:
                    header.put(156, 1)
                    header.put(128, mode == 1)
                top_modes[mb_x] = [mode] * 4
                left_modes = [mode] * 4
            else:
                for by in range(4):
                    left = left_modes[by]
                    for bx in range(4):
                        mode = rng.randrange(10)
                        put_tree(header, SUBBLOCK_TREE, SUBBLOCK_PROBABILITIES[top_modes[mb_x][bx]][left], mode)
                        top_modes[mb_x][bx] = mode
                        left = mode
                    left_modes[by] = left
            uv = rng.randrange(4)
            header.put(142, uv != 0)
            if uv:
                header.put(114, uv != 2)
                if uv != 2:
                    header.put(183, uv == 1)
            if skipped:
                top_nonzero[mb_x] = left_nonzero = 0
                if not is_subblocks:
                    top_nonzero_dc[mb_x] = left_nonzero_dc = 0
                continue
            y_step, y2_step, uv_step = steps(segment)
            first, plane = 0, 3
            if not is_subblocks:
                values = random_block(rng, 0, y2_step, 512)
                n = put_block(encoder, probabilities[1], top_nonzero_dc[mb_x] + left_nonzero_dc, values, 0)
                top_nonzero_dc[mb_x] = left_nonzero_dc = int(n > 0)
                first, plane = 1, 0
            top, left = top_nonzero[mb_x], left_nonzero
            for by in range(4):
                l = left >> by & 1
                for bx in range(4):
                    n = put_block(encoder, probabilities[plane], l + (top >> bx & 1), random_block(rng, first, y_step), first)
                    l = int(n > first)
                    top = top & ~(1 << bx) | l << bx
                left = left & ~(1 << by) | l << by
            for shift in (4, 6):
                for by in range(2):
                    l = left >> (shift + by) & 1
                    for bx in range(2):
                        n = put_block(encoder, probabilities[2], l + (top >> (shift + bx) & 1), random_block(rng, 0, uv_step), 0)
                        l = int(n > 0)
                        top = top & ~(1 << (shift + bx)) | l << (shift + bx)
                    left = left & ~(1 << (shift + by)) | l << (shift + by)
            top_nonzero[mb_x], left_nonzero = top, left
    first_partition = header.finish()
    token_data = [t.finish() for t in tokens]
    sizes = b"".join(struct.pack("<I", len(t))[:3] for t in token_data[:-1])
    tag = 0 | 0 << 1 | 1 << 4 | len(first_partition) << 5
    frame = struct.pack("<I", tag)[:3] + b"\x9d\x01\x2a" + struct.pack("<HH", width | scale << 14, height | scale << 14)
    return frame + first_partition + sizes + b"".join(token_data)


def vp8_file(name, width, height, seed, **options):
    reference(name, riff([chunk(b"VP8 ", vp8_frame(width, height, seed, **options))]))


vp8_file("vp8-simple.webp", 48, 40, 1, simple=True, level=30)
vp8_file("vp8-simple-sharp.webp", 37, 21, 2, simple=True, level=50, sharpness=3)
vp8_file("vp8-normal.webp", 48, 40, 3, level=25)
vp8_file("vp8-no-filter.webp", 33, 33, 4, level=0)
vp8_file("vp8-strong.webp", 40, 24, 5, level=63)
for sharpness in range(8):
    vp8_file(f"vp8-sharpness{sharpness}.webp", 32, 32, 10 + sharpness, level=12 + 7 * sharpness, sharpness=sharpness)
for partitions in (2, 4, 8):
    vp8_file(f"vp8-partitions{partitions}.webp", 24, 16 * partitions + 8, 20 + partitions, partitions=partitions, level=18)
vp8_file("vp8-segments-delta.webp", 64, 48, 30, segments=[(-10, -8), (0, 0), (12, 10), (30, 20)], level=20)
vp8_file("vp8-segments-absolute.webp", 64, 48, 31, segments=[(5, 10), (40, 0), (90, 40), (127, 63)], absolute=True, level=20)
vp8_file("vp8-segments-no-map.webp", 32, 32, 32, segments=[(10, 30), (None, None), (None, None), (None, None)], absolute=True, update_map=False, level=20)
vp8_file("vp8-segments-unfiltered.webp", 48, 32, 33, segments=[(None, 20), (None, 40), (None, None), (None, 10)], level=0)
vp8_file("vp8-deltas.webp", 48, 48, 40, deltas=[10, -3, 4, 2, -15, 6, 1, 0], level=30, subblocks=0.6)
vp8_file("vp8-deltas-simple.webp", 48, 48, 41, deltas=[-20, 0, 0, 0, 25, 0, 0, 0], level=30, simple=True)
vp8_file("vp8-quant-deltas.webp", 40, 40, 42, quant_deltas=(-15, 7, -8, 15, -3), quantizer=60)
vp8_file("vp8-q0.webp", 24, 24, 43, quantizer=0, level=5)
vp8_file("vp8-q127.webp", 24, 24, 44, quantizer=127, level=40)
vp8_file("vp8-no-skip.webp", 40, 40, 45, skip=False)
vp8_file("vp8-all-subblocks.webp", 64, 32, 46, subblocks=1.0, level=22)
vp8_file("vp8-whole-blocks.webp", 64, 32, 47, subblocks=0.0, level=22)
vp8_file("vp8-many-updates.webp", 32, 32, 48, updates=0.6)
vp8_file("vp8-1x1.webp", 1, 1, 49)
vp8_file("vp8-odd.webp", 17, 31, 50, level=15)
vp8_file("vp8-scaled.webp", 20, 20, 51, scale=2)

with open(os.path.join(HERE, "manifest.txt"), "w") as f:
    f.write("\n".join(manifest) + "\n")
print("made", len(manifest), "WebP test pictures")
