"""A web server for testing the Browser's loading (headless QEMU runs).

    python -I tests/browser-server.py [port, 8471] [log file]

QEMU's guest reaches it as http://10.0.2.2:<port>/. It speaks HTTP/1.1 with
keep-alive, from a thread per connection, and logs every request with its
connection (the client's port), so connection reuse and parallelism show.
What it serves:

    /pictures.html?n=40&delay=300  a page with a style sheet and n
                                   pictures, each sent after `delay` ms
                                   (so fetching them one at a time takes
                                   n x delay, six at a time about a sixth)
    /picture/<i>.png?delay=ms      a picture (a PNG made here)
    /halves.html?wait=3000         a long page: its first half, then after
                                   `wait` ms the rest (shown before it ends?)
    /style.css                     Cache-Control: max-age=3600, with an ETag
    /fresh.css                     Cache-Control: no-cache, with an ETag (so
                                   each load asks, and gets a 304)
    /scripts.html                  scripts trying fetch, XMLHttpRequest,
                                   AbortController and a WebSocket; each
                                   result is POSTed to /report and logged
    /data.json, /slow.txt          what those scripts ask for
    /download.bin?mb=20            a file to download, sent 256 KiB at a time
    /ws-real.html?url=wss://...    a page whose script talks to another
                                   WebSocket echo service (on the internet)
                                   and reports what it hears
    /echo                          a WebSocket echo server (RFC 6455): text
                                   and binary messages come back as they
                                   went, pings get pongs, closes are echoed
    /report                        (POST) logs "REPORT <body>"

Requests and reports are logged to stderr and, if given, a log file.
"""

import base64
import hashlib
import http.server
import socket
import struct
import sys
import threading
import time
import zlib
from urllib.parse import parse_qs, urlparse

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8471
LOG = open(sys.argv[2], "a", buffering=1) if len(sys.argv) > 2 else None
LOCK = threading.Lock()
GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def log(line):
    stamp = time.strftime("%H:%M:%S") + ".%03d" % (time.time() * 1000 % 1000)
    with LOCK:
        sys.stderr.write("%s %s\n" % (stamp, line))
        sys.stderr.flush()
        if LOG:
            LOG.write("%s %s\n" % (stamp, line))


def png(width, height, color):
    """A PNG of one colour, with a darker band so it isn't flat."""
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    rows = b""
    for y in range(height):
        shade = 0.6 if (y // 8) % 2 else 1.0
        pixel = bytes(int(c * shade) for c in color)
        rows += b"\x00" + pixel * width
    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


STYLE = b"""body { font-family: sans-serif; background: #f6f3ea; color: #222; margin: 0 auto; max-width: 900px; padding: 16px; }
h1 { color: #7a2e0e; } .grid img { width: 120px; height: 90px; margin: 4px; }
p.result { background: #fff; border: 1px solid #ccc; padding: 6px; }
"""

LOREM = ("Genesis reads this page as it arrives. " * 12).strip()


def pictures_page(count, delay):
    images = "".join('<img src="/picture/%d.png?delay=%d" alt="picture %d">' % (i, delay, i) for i in range(count))
    return ("<!doctype html><html><head><title>%d pictures</title><link rel=stylesheet href=/style.css><link rel=stylesheet href=/fresh.css></head>"
            "<body><h1>%d pictures, %d ms each</h1><p>Each picture is sent %d ms after it's asked for.</p><div class=grid>%s</div></body></html>"
            % (count, count, delay, delay, images)).encode()


def halves_page():
    head = "<!doctype html><html><head><title>Two halves</title><link rel=stylesheet href=/style.css></head><body><h1>The first half</h1>"
    first = head + "".join("<p>%d. %s</p>" % (i, LOREM) for i in range(60))
    second = "<h1>The second half</h1>" + "".join("<p>%d. %s</p>" % (i, LOREM) for i in range(60, 120)) + "</body></html>"
    return first.encode(), second.encode()


SCRIPTS = b"""<!doctype html><html><head><title>Scripts' requests</title><link rel=stylesheet href=/style.css></head>
<body><h1>Scripts' requests</h1><div id=out></div>
<script>
var results = [];
function report(name, value) {
  results.push(name + '=' + value);
  var p = document.createElement('p'); p.className = 'result'; p.textContent = name + ': ' + value;
  document.getElementById('out').appendChild(p);
  var x = new XMLHttpRequest(); x.open('POST', '/report'); x.send(name + '=' + value);
}
report('started', 'yes');
var order = ['sync'];
fetch('/data.json').then(function (r) { order.push('head'); return r.json(); }).then(function (d) { report('fetch-json', d.name + ' ' + d.items.length); report('order', order.join(',')); });
order.push('after-fetch');
fetch('/data.json').then(function (r) { return r.blob(); }).then(function (b) { report('fetch-blob', b.size + ' ' + b.type); });
var x = new XMLHttpRequest(); var states = [];
x.open('GET', '/slow.txt'); x.onreadystatechange = function () { states.push(x.readyState); };
x.onprogress = function (e) { states.push('p' + e.loaded); };
x.onload = function () { report('xhr', x.status + ' ' + x.responseText.length + ' ' + states.join(',')); };
x.send();
var c = new AbortController();
fetch('/slow.txt?abort', { signal: c.signal }).then(function (r) { return r.text(); }).then(function () { report('abort', 'not aborted'); }, function (e) { report('abort', e.name); });
setTimeout(function () { c.abort(); }, 50);
(async function () { var r = await fetch('/data.json'); var t = await r.text(); report('await', t.length); })();
try {
  var ws = new WebSocket('ws://' + location.host + '/echo', ['echo']);
  ws.binaryType = 'blob';
  var got = [];
  ws.onopen = function () { report('ws-open', ws.protocol + ' ' + ws.readyState); ws.send('hello'); ws.send(new Blob(['abcdef'])); };
  ws.onmessage = function (e) {
    got.push(typeof e.data === 'string' ? e.data : 'blob' + e.data.size);
    if (got.length === 2) { report('ws-echo', got.join(',')); ws.close(1000, 'done'); }
  };
  ws.onerror = function () { report('ws-error', 'yes'); };
  ws.onclose = function (e) { report('ws-close', e.code + ' ' + e.reason + ' ' + e.wasClean); };
} catch (e) { report('ws-throw', e.name + ' ' + e.message); }
</script></body></html>"""


REAL = """<!doctype html><title>WebSocket echo</title><h1>WebSocket echo: %s</h1><div id=out></div>
<script>
function report(name, value) {
  var p = document.createElement('p'); p.textContent = name + ': ' + value; document.getElementById('out').appendChild(p);
  var x = new XMLHttpRequest(); x.open('POST', '/report'); x.send('real-' + name + '=' + value);
}
var ws = new WebSocket('%s'); var heard = 0;
ws.onopen = function () { report('open', ws.url); ws.send('hello from Genesis'); };
ws.onmessage = function (e) { heard++; report('message', String(e.data).slice(0, 120)); if (String(e.data).indexOf('hello from Genesis') >= 0) { ws.close(1000, 'thanks'); } };
ws.onerror = function () { report('error', 'yes'); };
ws.onclose = function (e) { report('close', e.code + ' ' + e.wasClean + ' heard ' + heard); };
</script>"""


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):
        log("[port %d] %s" % (self.client_address[1], format % args))

    def send(self, status, body, kind="text/html; charset=utf-8", headers=()):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        for name, value in headers:
            self.send_header(name, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do_HEAD(self):
        self.do_GET()

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length).decode("utf-8", "replace")
        if self.path.startswith("/report"):
            log("REPORT " + body)
            self.send(204, b"", "text/plain")
        else:
            self.send(404, b"not here", "text/plain")

    def do_GET(self):
        url = urlparse(self.path)
        query = parse_qs(url.query)
        number = lambda name, default: int(query.get(name, [default])[0])
        path = url.path
        if path in ("/", "/index.html"):
            links = ["/pictures.html?n=40&delay=300", "/halves.html?wait=3000", "/scripts.html", "/download.bin?mb=20"]
            body = "<title>Loading tests</title><h1>Loading tests</h1><ul>%s</ul>" % "".join('<li><a href="%s">%s</a></li>' % (l, l) for l in links)
            return self.send(200, body.encode())
        if path == "/pictures.html":
            return self.send(200, pictures_page(number("n", 40), number("delay", 300)))
        if path.startswith("/picture/"):
            time.sleep(number("delay", 0) / 1000)
            index = int(path[len("/picture/"):].split(".")[0] or 0)
            color = ((index * 53) % 256, (index * 97) % 256, (index * 151) % 256)
            return self.send(200, png(120, 90, color), "image/png")
        if path == "/style.css":
            tag = '"style-1"'
            if self.headers.get("If-None-Match") == tag:
                return self.send(304, b"", "text/css", [("ETag", tag), ("Cache-Control", "max-age=3600")])
            return self.send(200, STYLE, "text/css", [("ETag", tag), ("Cache-Control", "max-age=3600")])
        if path == "/fresh.css":
            tag = '"fresh-1"'
            if self.headers.get("If-None-Match") == tag:
                return self.send(304, b"", "text/css", [("ETag", tag), ("Cache-Control", "no-cache")])
            return self.send(200, b"h1 { letter-spacing: 1px; }\n", "text/css", [("ETag", tag), ("Cache-Control", "no-cache")])
        if path == "/halves.html":
            first, second = halves_page()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(first) + len(second)))
            self.end_headers()
            self.wfile.write(first)
            self.wfile.flush()
            log("halves: first half sent (%d bytes)" % len(first))
            time.sleep(number("wait", 3000) / 1000)
            self.wfile.write(second)
            log("halves: second half sent")
            return
        if path == "/scripts.html":
            return self.send(200, SCRIPTS)
        if path == "/ws-real.html":
            target = query.get("url", ["wss://ws.postman-echo.com/raw"])[0].replace("'", "").replace("<", "")
            return self.send(200, (REAL % (target, target)).encode())
        if path == "/data.json":
            return self.send(200, b'{"name":"Genesis","items":[1,2,3,4]}', "application/json")
        if path == "/slow.txt":
            body = b"x" * 40000
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            for at in range(0, len(body), 10000):
                try:
                    self.wfile.write(body[at:at + 10000])
                    self.wfile.flush()
                except OSError:
                    return
                time.sleep(0.3)
            return
        if path == "/download.bin":
            size = number("mb", 20) << 20
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Disposition", 'attachment; filename="test-%dmb.bin"' % (size >> 20))
            self.send_header("Content-Length", str(size))
            self.end_headers()
            piece = bytes(range(256)) * 1024
            sent = 0
            while sent < size:
                part = piece[: min(len(piece), size - sent)]
                try:
                    self.wfile.write(part)
                except OSError:
                    log("download: stopped by the client at %d bytes" % sent)
                    return
                sent += len(part)
            log("download: all %d bytes sent" % sent)
            return
        if path == "/echo":
            return self.websocket()
        return self.send(404, b"not here", "text/plain")

    def websocket(self):
        key = self.headers.get("Sec-WebSocket-Key")
        if self.headers.get("Upgrade", "").lower() != "websocket" or not key:
            return self.send(400, b"a WebSocket, please", "text/plain")
        accept = base64.b64encode(hashlib.sha1((key + GUID).encode()).digest()).decode()
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        asked = [p.strip() for p in self.headers.get("Sec-WebSocket-Protocol", "").split(",") if p.strip()]
        if "echo" in asked:
            self.send_header("Sec-WebSocket-Protocol", "echo")
        self.end_headers()
        self.wfile.flush()
        log("ws: open (origin %s, protocols %s)" % (self.headers.get("Origin"), asked))
        self.close_connection = True
        reader = self.rfile

        def exactly(n):
            data = b""
            while len(data) < n:
                more = reader.read(n - len(data))
                if not more:
                    raise EOFError
                data += more
            return data

        def frame(opcode, payload):
            head = bytes([0x80 | opcode])
            if len(payload) < 126:
                head += bytes([len(payload)])
            elif len(payload) < 65536:
                head += bytes([126]) + struct.pack(">H", len(payload))
            else:
                head += bytes([127]) + struct.pack(">Q", len(payload))
            self.wfile.write(head + payload)
            self.wfile.flush()

        try:
            while True:
                b1, b2 = exactly(2)
                opcode, masked, length = b1 & 0x0F, b2 & 0x80, b2 & 0x7F
                if length == 126:
                    length = struct.unpack(">H", exactly(2))[0]
                elif length == 127:
                    length = struct.unpack(">Q", exactly(8))[0]
                if not masked:
                    log("ws: an unmasked frame from the client: failing")
                    frame(8, struct.pack(">H", 1002))
                    return
                mask = exactly(4)
                payload = bytes(b ^ mask[i % 4] for i, b in enumerate(exactly(length)))
                if opcode == 1:
                    log("ws: text %r" % payload.decode("utf-8", "replace")[:80])
                    frame(1, payload)
                elif opcode == 2:
                    log("ws: binary %d bytes" % len(payload))
                    frame(2, payload)
                elif opcode == 9:
                    frame(10, payload)
                elif opcode == 8:
                    code = struct.unpack(">H", payload[:2])[0] if len(payload) >= 2 else None
                    log("ws: close %s %r" % (code, payload[2:].decode("utf-8", "replace")))
                    frame(8, payload[:2])
                    return
        except (EOFError, ConnectionError, OSError):
            log("ws: the connection ended")


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True


server = Server(("127.0.0.1", PORT), Handler)
log("serving on 127.0.0.1:%d" % PORT)
server.serve_forever()
