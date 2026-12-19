"""Cuts ChatGPT's 3x2 storyboard into six boot-animation frames.

Usage: python -P -E tools/boot-frames.py docs/concepts/boot-storyboard.png kernel/splash 384

Each cell is found by splitting the picture into a 3x2 grid, then trimmed to
its content. The frames are lined up on the horizon (the brightest thin row)
and on the final frame's disc centre, so cross-fading between them doesn't
jitter, scaled to `size` pixels square, and faded at their edges into the
boot screen's exact background colour, so no frame shows a rectangle.
"""
import sys
from PIL import Image, ImageChops

BACKGROUND = (10, 10, 12)

src, out = sys.argv[1], sys.argv[2]
size = int(sys.argv[3]) if len(sys.argv) > 3 else 360
sheet = Image.open(src).convert('RGB')
W, H = sheet.size

# ChatGPT's black isn't quite the boot screen's, and has grain in it. Its
# background (the darkest common colour, from the corners) becomes exactly
# BACKGROUND, anything within a few steps of it too, and brighter colours
# are stretched to keep white white.
corners = [sheet.getpixel((x, y)) for x in (4, W - 5) for y in (4, H - 5)]
sheet_bg = tuple(sorted(c[i] for c in corners)[len(corners) // 2] for i in range(3))
print(f'storyboard background {sheet_bg}', file=sys.stderr)
GRAIN = 5
tables = []
for i in range(3):
    b, t = sheet_bg[i], BACKGROUND[i]
    table = []
    for v in range(256):
        if v <= b + GRAIN:
            table.append(t)
        else:
            table.append(min(255, t + (v - b - GRAIN) * (255 - t) // max(1, 255 - b - GRAIN)))
    tables.extend(table)
sheet = sheet.point(tables)
cw, ch = W // 3, H // 2
cells = [sheet.crop((c * cw, r * ch, (c + 1) * cw, (r + 1) * ch)) for r in range(2) for c in range(3)]


def luma(im):
    return im.convert('L')


def horizon_row(im):
    """The row with the most brightness spread wide across the cell: the
    horizon line."""
    g = luma(im)
    w, h = g.size
    px = g.load()
    best, best_y = -1, h // 2
    for y in range(h):
        # Width of bright pixels on this row.
        count = sum(1 for x in range(0, w, 2) if px[x, y] > 70)
        if count > best:
            best, best_y = count, y
    return best_y, best


def disc_box(im, horizon):
    """Bounding box of bright pixels above the horizon."""
    g = luma(im).point(lambda v: 255 if v > 150 else 0)
    w, h = g.size
    top = g.crop((0, 0, w, max(1, horizon - 3)))
    return top.getbbox()


info = []
for i, cell in enumerate(cells):
    y, count = horizon_row(cell)
    box = disc_box(cell, y)
    info.append((y, count, box))
    print(f'frame {i + 1}: horizon y={y} (width {count}), disc box={box}', file=sys.stderr)

def line_centre(im, y):
    """The middle of the horizon line: where its light starts and ends
    along row `y` (the disc is centred on it)."""
    g = luma(im)
    px = g.load()
    xs = [x for x in range(g.size[0]) if px[x, y] > 40]
    return (xs[0] + xs[-1]) // 2 if xs else g.size[0] // 2


# The final frame decides where things are: its horizon line's middle and
# height. Every frame is moved so its own line matches.
fy, _, fbox = info[5]
cx = line_centre(cells[5], fy)
for i, cell in enumerate(cells):
    y, _, box = info[i]
    dy = fy - y
    dx = cx - line_centre(cell, y)
    print(f'frame {i + 1}: moved by ({dx}, {dy})', file=sys.stderr)
    moved = Image.new('RGB', cell.size, BACKGROUND)
    moved.paste(cell, (dx, dy))
    # A square around the disc's centre, a little below it for the
    # reflection.
    half = min(cw, ch) // 2
    centre_y = fy
    square = moved.crop((cx - half, centre_y - half, cx + half, centre_y + half)).resize((size, size), Image.LANCZOS)
    # Fade the edges into the background.
    mask = Image.new('L', (size, size), 0)
    mp = mask.load()
    for yy in range(size):
        for xx in range(size):
            d = (((xx - size / 2) / (size / 2)) ** 2 + ((yy - size / 2) / (size / 2)) ** 2) ** 0.5
            t = min(max((d - 0.72) / 0.24, 0.0), 1.0)
            t = t * t * (3 - 2 * t)
            mp[xx, yy] = int(t * 255)
    bg = Image.new('RGB', (size, size), BACKGROUND)
    frame = Image.composite(bg, square, mask)
    # Nothing darker than the background (resizing rings a little at
    # bright edges).
    frame = ImageChops.lighter(frame, bg)
    frame.save(f'{out}/frame-{i + 1}.png', optimize=True)
print('ok', file=sys.stderr)
