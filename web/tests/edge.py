"""Where Microsoft Edge puts the boxes of the layout test pages.

For each page in web/tests/layout/*.html, Edge (headless) loads it with a
script added that reads every element-with-an-id's getBoundingClientRect,
and the positions are written next to the page as NAME.edge:

    viewport 800 600
    id x y width height
    id.scroll scrollWidth scrollHeight clientWidth clientHeight   (with data-scroll)
    id.offset offsetLeft offsetTop offsetWidth offsetHeight parent (with data-offset)
    ...

The layout tests (web/src/boxes/tests.rs) lay the same pages out and
compare. Run it again after changing a page:

    python web/tests/edge.py [page.html ...]

A page can ask for a window size with <meta name="window" content="800x600">,
and to be scrolled down before it's measured with <meta name="scroll" content="300">
(rects are then in the window, as scrolled).

With --noto, Edge draws the pages' text in Genesis's own fonts (fonts/noto:
Noto Sans, its italic, Noto Sans Mono, and the Devanagari, Gurmukhi and
Arabic ones for their scripts, given to Edge with @font-face), at the sizes
it would have used; the boxes go in NAME.noto.edge, which the tests compare
with Genesis laying the pages out in those fonts (text.html has only that).
"""

import base64
import html
import os
import re
import subprocess
import sys
import tempfile

EDGE = [
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
]

SCRIPT = """<script>
function __measure() {
  var wanted = document.querySelector('meta[name=scroll]');
  if (wanted) window.scrollTo(0, +wanted.content);
  var out = ["viewport " + innerWidth + " " + innerHeight + " " + scrollY];
  document.querySelectorAll("[id]").forEach(function (e) {
    if (e.id === "__rects") return;
    var r = e.getBoundingClientRect();
    out.push(e.id + " " + r.x + " " + r.y + " " + r.width + " " + r.height);
    if (e.hasAttribute("data-offset"))
      out.push(e.id + ".offset " + e.offsetLeft + " " + e.offsetTop + " " + e.offsetWidth + " " + e.offsetHeight + " " + (e.offsetParent ? e.offsetParent.id || e.offsetParent.tagName.toLowerCase() : "null"));
    if (e.hasAttribute("data-scroll"))
      out.push(e.id + ".scroll " + e.scrollWidth + " " + e.scrollHeight + " " + e.clientWidth + " " + e.clientHeight);
  });
  var pre = document.createElement("pre");
  pre.id = "__rects";
  pre.textContent = out.join("\\n");
  document.documentElement.appendChild(pre);
}
__START__
</script>"""

# At once, in Edge's own fonts.
START = "__measure();"

# In Genesis's fonts: every element's family made Genesis's (mono where it
# was monospace) at the size Edge had given it, then measured once the
# fonts are in.
NOTO_START = """
(function () {
  var all = Array.prototype.slice.call(document.querySelectorAll("body, body *"));
  var was = all.map(function (e) { var s = getComputedStyle(e); return [s.fontFamily, s.fontSize]; });
  all.forEach(function (e, i) {
    e.style.setProperty("font-family", /monospace/.test(was[i][0]) ? '"Genesis Mono"' : '"Genesis Sans"', "important");
    e.style.setProperty("font-size", was[i][1], "important");
  });
  // (Laid out once, so every face the text needs is asked for; each
  // script's faces loaded too, by a sample of it.)
  document.body.offsetWidth;
  var samples = ["BESbswy", "\\u0915\\u093f", "\\u0a15\\u0a3f", "\\u0628\\u0627"];
  var faces = ['16px "Genesis Sans"', 'italic 16px "Genesis Sans"', 'bold 16px "Genesis Sans"', '16px "Genesis Mono"'];
  var loads = [];
  faces.forEach(function (f) { samples.forEach(function (s) { loads.push(document.fonts.load(f, s)); }); });
  Promise.all(loads)
    .then(function () { document.body.offsetWidth; return document.fonts.ready; })
    .then(function () { __measure(); });
})();
"""

NOTO = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "fonts", "noto")


def noto_faces():
    """@font-face rules giving Edge Genesis's fonts (as data: addresses)."""
    def face(family, file, style, ranges=None):
        data = base64.b64encode(open(os.path.join(NOTO, file), "rb").read()).decode()
        only = f"unicode-range: {ranges}; " if ranges else ""
        return (f'@font-face {{ font-family: "{family}"; font-style: {style}; font-weight: 100 900; {only}'
                f'src: url(data:font/ttf;base64,{data}) format("truetype"); }}')
    # (Other scripts in their Noto fonts, by the characters they cover, as
    # Genesis falls back to them.)
    scripts = [
        ("NotoSansDevanagari.ttf", "U+0900-097F, U+1CD0-1CFF, U+A8E0-A8FF"),
        ("NotoSansGurmukhi.ttf", "U+0A00-0A7F"),
        ("NotoSansArabic.ttf", "U+0600-06FF, U+0750-077F, U+08A0-08FF, U+FB50-FDFF, U+FE70-FEFF"),
    ]
    rules = [face("Genesis Sans", "NotoSans.ttf", "normal"), face("Genesis Sans", "NotoSans-Italic.ttf", "italic"),
             face("Genesis Mono", "NotoSansMono.ttf", "normal")]
    for file, ranges in scripts:
        for family in ("Genesis Sans", "Genesis Mono"):
            for style in ("normal", "italic"):
                rules.append(face(family, file, style, ranges))
    return "<style>" + "\n".join(rules) + "</style>"


def edge():
    for path in EDGE:
        if os.path.exists(path):
            return path
    sys.exit("Microsoft Edge isn't installed where expected")


def measure(page, profile, noto=False):
    text = open(page, encoding="utf-8").read()
    size = re.search(r'<meta name="window" content="(\d+)x(\d+)">', text)
    width, height = (int(size.group(1)), int(size.group(2))) if size else (800, 600)
    rects = run(text, profile, width, height, noto)
    # Headless Edge's window is bigger than its viewport: ask again for one
    # whose viewport is the size wanted.
    got = rects.splitlines()[0].split()
    if (int(got[1]), int(got[2])) != (width, height):
        rects = run(text, profile, 2 * width - int(got[1]), 2 * height - int(got[2]), noto)
    return rects


def run(text, profile, width, height, noto=False):
    # The script runs once the page is read (at the end of its body).
    script = SCRIPT.replace("__START__", NOTO_START if noto else START)
    marked = text.replace("</body>", script + "</body>") if "</body>" in text else text + script
    if noto:
        faces = noto_faces()
        marked = marked.replace("<head>", "<head>" + faces, 1) if "<head>" in marked else faces + marked
    # (With a byte order mark: Edge reads a file without one, or a <meta
    # charset>, as Windows-1252.)
    with tempfile.NamedTemporaryFile("w", suffix=".html", delete=False, encoding="utf-8-sig") as f:
        f.write(marked)
        temp = f.name
    try:
        # (Time for the fonts to come in before the page is read back.)
        wait = ["--virtual-time-budget=10000"] if noto else []
        # (Edge now and then never answers: asked again.)
        for attempt in range(3):
            try:
                result = subprocess.run(
                    [edge(), "--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run",
                     "--user-data-dir=" + profile, f"--window-size={width},{height}"] + wait +
                    ["--dump-dom", "file:///" + temp.replace("\\", "/")],
                    capture_output=True, text=True, encoding="utf-8", timeout=60)
                break
            except subprocess.TimeoutExpired:
                if attempt == 2:
                    raise
    finally:
        os.unlink(temp)
    found = re.search(r'<pre id="__rects">(.*?)</pre>', result.stdout, re.S)
    if not found:
        sys.exit(f"{page}: Edge gave nothing back\n{result.stderr[-2000:]}")
    return html.unescape(found.group(1))


def main():
    here = os.path.join(os.path.dirname(os.path.abspath(__file__)), "layout")
    args = sys.argv[1:]
    noto = "--noto" in args
    args = [a for a in args if a != "--noto"]
    pages = args or sorted(os.path.join(here, p) for p in os.listdir(here) if p.endswith(".html"))
    profile = tempfile.mkdtemp(prefix="edge-layout-")
    for page in pages:
        rects = measure(page, profile, noto)
        out = os.path.splitext(page)[0] + (".noto.edge" if noto else ".edge")
        with open(out, "w", encoding="utf-8", newline="\n") as f:
            f.write(rects.strip() + "\n")
        print(f"{os.path.basename(page)}: {len(rects.splitlines()) - 1} boxes")


if __name__ == "__main__":
    main()
