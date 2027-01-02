# Compares genesis-svg's drawings with Microsoft Edge's.
#
# For each SVG given (or every one in testdata/cases), draws it with
# genesis-svg (the svgrender example) and with Edge (headless, as an <img>
# the same size, on a see-through page), then measures the difference of
# their premultiplied pixels: the average over every channel, the largest,
# and the share of pixels off by more than 48 in any channel. A picture
# passes when the average is at most 2 (of 255) and under 1% of its pixels
# are off by more than 48. Edges differ a little anyway: genesis-svg
# covers each pixel by its exact area, while Chrome samples four heights in
# each pixel row, so a horizontal edge can come out up to 1/8 (32) away;
# real mistakes show up as whole shapes, far past 48.
#
#   python svg\testdata\compare.py OUT_DIR [--save-references] [--scale N] [files...]
#
# --scale N draws each at N times its own size (small icons hide mistakes).
#
# OUT_DIR gets both drawings and a side-by-side picture of each that
# fails. --save-references copies Edge's drawings into testdata/reference
# (which `cargo test -p genesis-svg` compares against, without Edge).

import os
import shutil
import subprocess
import sys
import tempfile

from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
EDGE = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
AVERAGE, SHARE, BAD = 2.0, 0.01, 48


def edge(svg, width, height, out, profile):
    """Edge's drawing of `svg` at width x height, as RGBA (None if Edge
    doesn't manage it)."""
    for attempt in range(2):
        try:
            return edge_once(svg, width, height, out, os.path.join(profile, f"{os.path.basename(out)}-{attempt}"))
        except (subprocess.SubprocessError, OSError):
            pass
    return None


def edge_once(svg, width, height, out, profile):
    os.makedirs(profile, exist_ok=True)
    page = os.path.join(profile, "page.html")
    with open(page, "w", encoding="utf-8") as f:
        f.write(f'<!doctype html><html><body style="margin:0;background:transparent">'
                f'<img src="{"file:///" + os.path.abspath(svg).replace(os.sep, "/")}" style="display:block;width:{width}px;height:{height}px"></body></html>')
    shot = out + ".edge.png"
    window = (max(width, 64), max(height, 64))
    subprocess.run([EDGE, "--headless", "--disable-gpu", "--hide-scrollbars", "--force-device-scale-factor=1", "--no-first-run",
                    "--disable-extensions", "--allow-file-access-from-files", "--default-background-color=00000000",
                    f"--user-data-dir={os.path.join(profile, 'edge')}", f"--screenshot={shot}", f"--window-size={window[0]},{window[1]}",
                    "file:///" + page.replace(os.sep, "/")], check=True, timeout=30,
                   # Not captured: Edge's helper processes would hold the
                   # pipes open after a timeout, and this would wait forever.
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return Image.open(shot).convert("RGBA").crop((0, 0, width, height))


def premultiplied(pixel):
    r, g, b, a = pixel
    return (r * a // 255, g * a // 255, b * a // 255, a)


def compare(ours, theirs):
    total, worst, bad = 0, 0, 0
    a, b = list(ours.getdata()), list(theirs.getdata())
    for p, q in zip(a, b):
        p, q = premultiplied(p), premultiplied(q)
        d = [abs(x - y) for x, y in zip(p, q)]
        total += sum(d)
        worst = max(worst, max(d))
        bad += max(d) > BAD
    n = len(a)
    return total / (4 * n), worst, bad / n


def main():
    args = sys.argv[1:]
    out = args.pop(0)
    save = "--save-references" in args
    scale = []
    if "--scale" in args:
        i = args.index("--scale")
        scale = ["--scale", args[i + 1]]
        del args[i:i + 2]
    args = [a for a in args if not a.startswith("--")]
    os.makedirs(out, exist_ok=True)
    files = args or sorted(os.path.join(HERE, "cases", f) for f in os.listdir(os.path.join(HERE, "cases")) if f.endswith(".svg"))
    run = subprocess.run(["cargo", "run", "-q", "-p", "genesis-svg", "--release", "--example", "svgrender", "--target-dir",
                          os.path.join(os.environ["LOCALAPPDATA"], "genesis-os", "webp-svg-target"), "--", out] + scale + files,
                         check=True, capture_output=True, text=True, cwd=ROOT)
    sizes = {}
    for line in run.stdout.splitlines():
        path, size, _ = line.rsplit(" ", 2)
        w, h = size.split("x")
        sizes[path] = (int(w), int(h))
    failures = 0
    with tempfile.TemporaryDirectory() as profile:
        for svg in files:
            name = os.path.splitext(os.path.basename(svg))[0]
            if svg not in sizes:
                print(f"{name}: genesis-svg couldn't read it")
                failures += 1
                continue
            w, h = sizes[svg]
            ours = Image.frombytes("RGBA", (w, h), open(os.path.join(out, name + ".rgba"), "rb").read())
            theirs = edge(svg, w, h, os.path.join(out, name), profile)
            if theirs is None:
                print(f"skip {name:28} Edge didn't draw it", flush=True)
                continue
            average, worst, share = compare(ours, theirs)
            ok = average <= AVERAGE and share <= SHARE
            failures += not ok
            print(f"{'pass' if ok else 'FAIL'} {name:28} {w}x{h}  average {average:5.2f}  largest {worst:3}  off by >{BAD}: {share * 100:5.2f}%", flush=True)
            ours.save(os.path.join(out, name + ".ours.png"))
            if not ok:
                side = Image.new("RGBA", (w * 2 + 4, h), (255, 0, 255, 255))
                side.paste(ours, (0, 0))
                side.paste(theirs, (w + 4, 0))
                side.save(os.path.join(out, name + ".side.png"))
            if save:
                os.makedirs(os.path.join(HERE, "reference"), exist_ok=True)
                theirs.save(os.path.join(HERE, "reference", name + ".png"), optimize=True)
    print(f"{len(files) - failures} of {len(files)} pass")


main()
