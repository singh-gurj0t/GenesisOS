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
"""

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
(function () {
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
})();
</script>"""


def edge():
    for path in EDGE:
        if os.path.exists(path):
            return path
    sys.exit("Microsoft Edge isn't installed where expected")


def measure(page, profile):
    text = open(page, encoding="utf-8").read()
    size = re.search(r'<meta name="window" content="(\d+)x(\d+)">', text)
    width, height = (int(size.group(1)), int(size.group(2))) if size else (800, 600)
    rects = run(text, profile, width, height)
    # Headless Edge's window is bigger than its viewport: ask again for one
    # whose viewport is the size wanted.
    got = rects.splitlines()[0].split()
    if (int(got[1]), int(got[2])) != (width, height):
        rects = run(text, profile, 2 * width - int(got[1]), 2 * height - int(got[2]))
    return rects


def run(text, profile, width, height):
    # The script runs once the page is read (at the end of its body).
    marked = text.replace("</body>", SCRIPT + "</body>") if "</body>" in text else text + SCRIPT
    with tempfile.NamedTemporaryFile("w", suffix=".html", delete=False, encoding="utf-8") as f:
        f.write(marked)
        temp = f.name
    try:
        result = subprocess.run(
            [edge(), "--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run",
             "--user-data-dir=" + profile, f"--window-size={width},{height}",
             "--dump-dom", "file:///" + temp.replace("\\", "/")],
            capture_output=True, text=True, encoding="utf-8", timeout=120)
    finally:
        os.unlink(temp)
    found = re.search(r'<pre id="__rects">(.*?)</pre>', result.stdout, re.S)
    if not found:
        sys.exit(f"{page}: Edge gave nothing back\n{result.stderr[-2000:]}")
    return html.unescape(found.group(1))


def main():
    here = os.path.join(os.path.dirname(os.path.abspath(__file__)), "layout")
    pages = sys.argv[1:] or sorted(os.path.join(here, p) for p in os.listdir(here) if p.endswith(".html"))
    profile = tempfile.mkdtemp(prefix="edge-layout-")
    for page in pages:
        rects = measure(page, profile)
        out = os.path.splitext(page)[0] + ".edge"
        with open(out, "w", encoding="utf-8", newline="\n") as f:
            f.write(rects.strip() + "\n")
        print(f"{os.path.basename(page)}: {len(rects.splitlines()) - 1} boxes")


if __name__ == "__main__":
    main()
