"""Builds a VP9 + Opus WebM for testing the Video app's sound, from
official test vectors (there's no encoder here):

    python -I audio/tools/make_test_webm.py <video.ivf> <audio.bit> <seconds> <out.webm> [first packet] [--cues=end|front]

- video: a libvpx VP9 test vector in IVF form (e.g. vp90-2-12-droppable_1.ivf,
  99 frames of 352x288 at 30 frames/s), repeated from its keyframe to fill
  the time;
- audio: packets from an Opus test vector (`.bit`, e.g. testvector11.bit),
  as many as fill the time (from the given packet on, so the sound can
  start mid-music rather than in silence), with an OpusHead saying stereo, a pre-skip of
  312 samples (6.5 ms, as libopus encoders use) and the matching WebM
  CodecDelay, and an 80 ms SeekPreRoll.

Each Cluster starts at a keyframe (the clip's first frame, each time round).
With --cues, the file gets a SeekHead and Cues (an index of the Clusters
for seeking), at the end as ffmpeg and mkvmerge write them, or before the
Clusters as YouTube's (DASH) files have them; without, it has neither. The
sound goes round the vector's packets again if it's longer than they are.

It also writes <out.webm>.opus.bit, the audio packets used, in the vectors'
format, so the expected sound can be decoded on the host to compare with
what Genesis played.
"""

import struct
import sys


def vint_size(n):
    """An EBML element size (8 bytes, always enough here)."""
    return bytes([0x01]) + n.to_bytes(7, 'big')


def element(eid, payload):
    idb = eid.to_bytes((eid.bit_length() + 7) // 8, 'big')
    return idb + vint_size(len(payload)) + payload


def uint(eid, v):
    n = max(1, (v.bit_length() + 7) // 8)
    return element(eid, v.to_bytes(n, 'big'))


def string(eid, s):
    return element(eid, s.encode())


def float64(eid, v):
    return element(eid, struct.pack('>d', v))


def uint8(eid, v):
    """A uint in exactly 8 bytes (so sizes don't depend on values)."""
    return element(eid, v.to_bytes(8, 'big'))


def ivf_frames(path):
    d = open(path, 'rb').read()
    assert d[:4] == b'DKIF', 'not an IVF file'
    assert d[8:12] == b'VP90', 'not VP9'
    w, h = struct.unpack('<HH', d[12:16])
    rate, scale = struct.unpack('<II', d[16:24])
    hlen = struct.unpack('<H', d[6:8])[0]
    pos = hlen
    frames = []
    while pos + 12 <= len(d):
        size, pts = struct.unpack('<IQ', d[pos:pos + 12])
        pos += 12
        frames.append((pts, d[pos:pos + size]))
        pos += size
    return w, h, rate, scale, frames


def bit_packets(path):
    d = open(path, 'rb').read()
    pos = 0
    out = []
    while pos + 8 <= len(d):
        n, rng = struct.unpack('>II', d[pos:pos + 8])
        pos += 8
        out.append((d[pos:pos + n], rng))
        pos += n
    return out


def opus_samples(p):
    """Samples per channel at 48 kHz in an Opus packet (RFC 6716 3.1)."""
    toc = p[0]
    if toc & 0x80:
        fs = (48000 << ((toc >> 3) & 3)) // 400
    elif toc & 0x60 == 0x60:
        fs = 960 if toc & 0x08 else 480
    else:
        k = (toc >> 3) & 3
        fs = 2880 if k == 3 else (48000 << k) // 100
    code = toc & 3
    count = 1 if code == 0 else 2 if code in (1, 2) else p[1] & 0x3f
    return fs * count


def main():
    args = [a for a in sys.argv[1:] if not a.startswith('--')]
    cues_mode = next((a.split('=', 1)[1] for a in sys.argv[1:] if a.startswith('--cues=')), None)
    ivf, bit, seconds, out = args[0], args[1], float(args[2]), args[3]
    first_packet = int(args[4]) if len(args) > 4 else 0
    w, h, rate, scale, frames = ivf_frames(ivf)
    period_ns = 1_000_000_000 * scale // rate
    clip_ns = len(frames) * period_ns
    blocks = []  # (time_ns, track, keyframe, data)
    t0 = frames[0][0]
    rep = 0
    while rep * clip_ns < seconds * 1e9:
        for i, (pts, data) in enumerate(frames):
            t = rep * clip_ns + (pts - t0) * 1_000_000_000 * scale // rate
            if t >= seconds * 1e9:
                break
            # Each repetition starts at the clip's keyframe.
            blocks.append((t, 1, i == 0, data))
        rep += 1
    pre_skip = 312
    codec_delay_ns = pre_skip * 1_000_000_000 // 48000
    t = 0
    used = []
    packets = [(p, rng) for p, rng in bit_packets(bit)[first_packet:] if p]
    k = 0
    while t < seconds * 1e9 + codec_delay_ns:
        p, rng = packets[k % len(packets)]
        k += 1
        blocks.append((t, 2, True, p))
        used.append((p, rng))
        t += opus_samples(p) * 1_000_000_000 // 48000
    blocks.sort(key=lambda b: (b[0], b[1]))
    head = b'OpusHead' + bytes([1, 2]) + struct.pack('<HIhB', pre_skip, 48000, 0, 0)
    info = uint(0x2AD7B1, 1_000_000) + string(0x4D80, 'Genesis make_test_webm') + string(0x5741, 'Genesis make_test_webm') + float64(0x4489, seconds * 1000.0)
    video = element(0xAE, uint(0xD7, 1) + uint(0x73C5, 1) + uint(0x83, 1) + string(0x86, 'V_VP9') + uint(0x23E383, period_ns)
                    + element(0xE0, uint(0xB0, w) + uint(0xBA, h)))
    audio = element(0xAE, uint(0xD7, 2) + uint(0x73C5, 2) + uint(0x83, 2) + string(0x86, 'A_OPUS') + element(0x63A2, head)
                    + uint(0x56AA, codec_delay_ns) + uint(0x56BB, 80_000_000) + element(0xE1, float64(0xB5, 48000.0) + uint(0x9F, 2)))
    tracks = element(0x1654AE6B, video + audio)
    # Clusters, each starting at a video keyframe.
    cluster_list = []  # (start ms, bytes)
    i = 0
    while i < len(blocks):
        start_ms = blocks[i][0] // 1_000_000
        body = uint(0xE7, start_ms)
        first = True
        while i < len(blocks):
            tms, track, key, data = blocks[i]
            rel = tms // 1_000_000 - start_ms
            if not first and ((track == 1 and key) or rel > 30000):
                break
            first = False
            body += element(0xA3, bytes([0x80 | track]) + struct.pack('>h', rel) + bytes([0x80 if key else 0]) + data)
            i += 1
        cluster_list.append((start_ms, element(0x1F43B675, body)))
    clusters = b''.join(c for _, c in cluster_list)
    ebml = element(0x1A45DFA3, uint(0x4286, 1) + uint(0x42F7, 1) + uint(0x42F2, 4) + uint(0x42F3, 8) + string(0x4282, 'webm')
                   + uint(0x4287, 4) + uint(0x4285, 2))
    head_part = element(0x1549A966, info) + tracks

    def cues_for(clusters_at):
        points = b''
        at = clusters_at
        for start_ms, c in cluster_list:
            points += element(0xBB, uint8(0xB3, start_ms) + element(0xB7, uint8(0xF7, 1) + uint8(0xF1, at)))
            at += len(c)
        return element(0x1C53BB6B, points)

    def seek_head(cues_at):
        return element(0x114D9B74, element(0x4DBB, element(0x53AB, bytes([0x1C, 0x53, 0xBB, 0x6B])) + uint8(0x53AC, cues_at)))

    if cues_mode == 'end':
        sh_len = len(seek_head(0))
        clusters_at = sh_len + len(head_part)
        cues = cues_for(clusters_at)
        body = seek_head(clusters_at + len(clusters)) + head_part + clusters + cues
    elif cues_mode == 'front':
        sh_len = len(seek_head(0))
        cues_at = sh_len + len(head_part)
        cues_len = len(cues_for(0))
        cues = cues_for(cues_at + cues_len)
        body = seek_head(cues_at) + head_part + cues + clusters
    else:
        body = head_part + clusters
    segment = element(0x18538067, body)
    with open(out, 'wb') as f:
        f.write(ebml + segment)
    with open(out + '.opus.bit', 'wb') as f:
        for p, rng in used:
            f.write(struct.pack('>II', len(p), rng) + p)
    nv = sum(1 for b in blocks if b[1] == 1)
    print('%s: %dx%d, %d video frames, %d Opus packets, %d Clusters, Cues %s, %.1f s, %d bytes'
          % (out, w, h, nv, len(used), len(cluster_list), cues_mode or 'none', seconds, len(ebml + segment)))


if __name__ == '__main__':
    main()
