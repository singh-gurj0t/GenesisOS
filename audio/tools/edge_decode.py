"""Decodes a sound file with Edge's own decoders (Web Audio's
decodeAudioData, at 48 kHz), as a reference: python edge_decode.py in out.s16.
A little local server (port 8093; 8000 is other tests') gives Edge the page
and the file, and takes back the decoded samples (16-bit stereo,
little-endian) that the page POSTs. Edge runs headless with a profile of its
own, and its output isn't piped (its helper processes keep pipes open)."""
import http.server
import os
import subprocess
import sys
import tempfile
import threading

source, output = sys.argv[1], sys.argv[2]
# The rate to decode at (Edge resamples to it): 48 kHz unless given.
RATE = sys.argv[3] if len(sys.argv) > 3 else '48000'
PORT = 8093
PAGE = b"""<!doctype html><script>
fetch('/song').then(r => r.arrayBuffer()).then(data => new OfflineAudioContext(2, 48000, 48000).decodeAudioData(data)).then(b => {
  const n = b.length, l = b.getChannelData(0), r = b.getChannelData(b.numberOfChannels > 1 ? 1 : 0);
  const pcm = new Int16Array(n * 2);
  for (let i = 0; i < n; i++) {
    pcm[2*i] = Math.max(-32768, Math.min(32767, Math.round(l[i] * 32768)));
    pcm[2*i+1] = Math.max(-32768, Math.min(32767, Math.round(r[i] * 32768)));
  }
  return fetch('/result?rate=' + b.sampleRate + '&channels=' + b.numberOfChannels, {method: 'POST', body: pcm.buffer});
}).catch(e => fetch('/result?error=' + encodeURIComponent(String(e)), {method: 'POST', body: ''}));
</script>""".replace(b'48000, 48000', f'{RATE}, {RATE}'.encode())
done = threading.Event()
result = {}


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        body = PAGE if self.path == '/' else open(source, 'rb').read() if self.path == '/song' else b''
        self.send_response(200 if body else 404)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get('Content-Length', 0))
        result['query'] = self.path
        result['data'] = self.rfile.read(length)
        self.send_response(200)
        self.send_header('Content-Length', '0')
        self.end_headers()
        done.set()


server = http.server.ThreadingHTTPServer(('127.0.0.1', PORT), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
work = tempfile.mkdtemp(prefix='edge-audio-')
edge = r'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'
process = subprocess.Popen([edge, '--headless=new', '--disable-gpu', f'--user-data-dir={os.path.join(work, "profile")}',
                            f'http://127.0.0.1:{PORT}/'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
finished = done.wait(90)
process.terminate()
server.shutdown()
if not finished:
    sys.exit('Edge sent nothing back')
if 'error=' in result['query']:
    sys.exit('Edge: ' + result['query'])
open(output, 'wb').write(result['data'])
print(f"Edge: {result['query']}, {len(result['data']) // 4} frames")
