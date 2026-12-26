"""A web server for testing Genesis's streaming downloads (`streamtest`).

Python's own `http.server` speaks HTTP/1.0, closes every connection and
ignores Range, so it can't test what streams are for. This one serves the
files in a folder over HTTP/1.1 with keep-alive and ranges, and logs each
request with its connection (the client's port), so connection reuse shows:

    python -I tests/stream-server.py <folder> [port, 8000]

QEMU's guest reaches it as http://10.0.2.2:<port>/. Besides /<file>:

    /chunked/<file>  the file in chunks of varied sizes (Transfer-Encoding)
    /slow/<file>     the first 256 KiB, 16 KiB every 100 ms
    /hang/<file>     says the whole file is coming, sends 64 KiB, then
                     nothing for two minutes (to end a program mid-read)
"""

import http.server
import os
import re
import sys
import time

FOLDER = os.path.abspath(sys.argv[1])
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 8000


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):
        sys.stderr.write("[port %d] %s\n" % (self.client_address[1], format % args))
        sys.stderr.flush()

    def file(self, name):
        path = os.path.abspath(os.path.join(FOLDER, name))
        if not path.startswith(FOLDER + os.sep) or not os.path.isfile(path):
            return None
        with open(path, "rb") as f:
            return f.read()

    def fail(self, code):
        self.send_response(code)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_HEAD(self):
        self.answer(body=False)

    def do_GET(self):
        self.answer(body=True)

    def answer(self, body):
        path = self.path.split("?")[0].lstrip("/")
        if path.startswith("chunked/"):
            data = self.file(path[len("chunked/"):])
            if data is None:
                return self.fail(404)
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            if body:
                at, size = 0, 1
                while at < len(data):
                    piece = data[at:at + size]
                    self.wfile.write(b"%x;n=%d\r\n" % (len(piece), at) + piece + b"\r\n")
                    at += len(piece)
                    size = size * 7 % 70001 + 1
                self.wfile.write(b"0\r\nX-Trailer: done\r\n\r\n")
            return
        if path.startswith("hang/"):
            data = self.file(path[len("hang/"):])
            if data is None:
                return self.fail(404)
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            if body:
                self.wfile.write(data[:64 * 1024])
                self.wfile.flush()
                time.sleep(120)
            return
        if path.startswith("slow/"):
            data = self.file(path[len("slow/"):])
            if data is None:
                return self.fail(404)
            data = data[:256 * 1024]
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            if body:
                for at in range(0, len(data), 16 * 1024):
                    self.wfile.write(data[at:at + 16 * 1024])
                    self.wfile.flush()
                    time.sleep(0.1)
            return
        data = self.file(path)
        if data is None:
            return self.fail(404)
        start, end, status = 0, len(data) - 1, 200
        wanted = self.headers.get("Range")
        if wanted:
            match = re.fullmatch(r"bytes=(\d+)-(\d*)", wanted.strip())
            if not match or int(match.group(1)) >= len(data):
                self.send_response(416)
                self.send_header("Content-Range", "bytes */%d" % len(data))
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            start = int(match.group(1))
            end = min(int(match.group(2)), len(data) - 1) if match.group(2) else len(data) - 1
            status = 206
        self.send_response(status)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(end - start + 1))
        if status == 206:
            self.send_header("Content-Range", "bytes %d-%d/%d" % (start, end, len(data)))
        self.end_headers()
        if body:
            self.wfile.write(data[start:end + 1])


server = http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
sys.stderr.write("serving %s on 127.0.0.1:%d\n" % (FOLDER, PORT))
server.serve_forever()
