"""Serves a folder of test pages and media to Browser under QEMU (or to
Chrome on the build machine, for comparison), with the right content types
(pages as text/html, videos as video/webm or video/mp4), byte ranges and
kept-alive connections, as real sites do.

    python -I tests/media-server.py <folder> [port, 8078]

QEMU's guest reaches it as http://10.0.2.2:<port>/. Each request is logged
to the console with its range, so how a player fetches shows.
"""

import http.server
import os
import re
import sys

FOLDER = os.path.abspath(sys.argv[1])
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 8078

TYPES = {
    ".html": "text/html; charset=utf-8",
    ".js": "text/javascript",
    ".css": "text/css",
    ".json": "application/json",
    ".webm": "video/webm",
    ".mp4": "video/mp4",
    ".m4s": "video/mp4",
    ".opus": "audio/ogg",
    ".png": "image/png",
    ".jpg": "image/jpeg",
}


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        sys.stdout.write("%s %s\n" % (self.client_address[1], fmt % args))
        sys.stdout.flush()

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path.endswith("/"):
            path += "index.html"
        name = os.path.normpath(os.path.join(FOLDER, path.lstrip("/")))
        if not name.startswith(FOLDER) or not os.path.isfile(name):
            body = b"not found"
            self.send_response(404)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        size = os.path.getsize(name)
        kind = TYPES.get(os.path.splitext(name)[1].lower(), "application/octet-stream")
        start, end = 0, size - 1
        ranged = self.headers.get("Range")
        m = re.match(r"bytes=(\d*)-(\d*)$", ranged or "")
        if m and (m.group(1) or m.group(2)):
            if m.group(1):
                start = int(m.group(1))
                end = int(m.group(2)) if m.group(2) else size - 1
            else:
                start = max(0, size - int(m.group(2)))
            end = min(end, size - 1)
            if start > end:
                self.send_response(416)
                self.send_header("Content-Range", "bytes */%d" % size)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            self.send_response(206)
            self.send_header("Content-Range", "bytes %d-%d/%d" % (start, end, size))
        else:
            self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(end - start + 1))
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        with open(name, "rb") as f:
            f.seek(start)
            left = end - start + 1
            while left > 0:
                chunk = f.read(min(left, 64 * 1024))
                if not chunk:
                    break
                self.wfile.write(chunk)
                left -= len(chunk)


http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
