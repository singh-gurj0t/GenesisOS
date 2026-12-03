"""Copies the Opus packets of a WebM file into an Ogg Opus file (RFC 7845):
python webm2ogg.py in.webm out.opus. A test file for Genesis's Ogg reader."""
import struct
import sys

data = open(sys.argv[1], 'rb').read()


def vint(at, keep_marker=False):
    first = data[at]
    length = 1
    while length <= 8 and not first & (0x80 >> (length - 1)):
        length += 1
    value = first if keep_marker else first & (0xFF >> length)
    for b in data[at + 1:at + length]:
        value = value << 8 | b
    return value, at + length


MASTERS = {0x18538067, 0x1654AE6B, 0xAE, 0x1F43B675, 0xA0}
private, packets = None, []


def walk(start, end):
    global private
    at = start
    while at < end:
        ident, at = vint(at, True)
        size, at = vint(at)
        body_end = min(at + size, len(data)) if size < (1 << 56) - 1 else end
        if ident in MASTERS:
            walk(at, body_end)
        elif ident == 0x63A2:
            private = data[at:body_end]
        elif ident in (0xA3, 0xA1):  # SimpleBlock, Block
            track, p = vint(at)
            flags = data[p + 2]
            assert flags & 0x06 == 0, 'laced blocks not handled'
            packets.append(data[p + 3:body_end])
        at = body_end


walk(0, len(data))
assert private and private.startswith(b'OpusHead'), 'no OpusHead'
pre_skip = struct.unpack('<H', private[10:12])[0]


def samples(packet):
    """Samples (48 kHz) in an Opus packet, from its TOC (RFC 6716 3.1)."""
    toc = packet[0]
    config = toc >> 3
    if config < 12:
        size = [480, 960, 1920, 2880][config % 4]
    elif config < 16:
        size = [480, 960][config % 2]
    else:
        size = [120, 240, 480, 960][config % 4]
    code = toc & 3
    frames = 1 if code == 0 else 2 if code in (1, 2) else packet[1] & 0x3F
    return size * frames


def crc32(buf):
    crc = 0
    for b in buf:
        crc ^= b << 24
        for _ in range(8):
            crc = (crc << 1 ^ 0x04C11DB7) & 0xFFFFFFFF if crc & 0x80000000 else crc << 1 & 0xFFFFFFFF
    return crc


pages, sequence = [], 0


def page(packets_on_page, granule, flags):
    global sequence
    lacing = b''
    for p in packets_on_page:
        lacing += b'\xff' * (len(p) // 255) + bytes([len(p) % 255])
    header = b'OggS' + bytes([0, flags]) + struct.pack('<qIII', granule, 0x6E656761, sequence, 0) + bytes([len(lacing)])
    body = header + lacing + b''.join(packets_on_page)
    body = body[:22] + struct.pack('<I', crc32(body)) + body[26:]
    sequence += 1
    pages.append(body)


tags = b'OpusTags' + struct.pack('<I', 7) + b'Genesis' + struct.pack('<I', 2)
for comment in (b'TITLE=Bear (Ogg test)', b'ARTIST=Chromium test data'):
    tags += struct.pack('<I', len(comment)) + comment
page([private], 0, 0x02)
page([tags], 0, 0)
granule = pre_skip * 0  # granule counts decoded samples, pre-skip included
group = []
for i, p in enumerate(packets):
    group.append(p)
    granule += samples(p)
    last = i == len(packets) - 1
    if len(group) == 10 or last:
        page(group, granule, 0x04 if last else 0)
        group = []
open(sys.argv[2], 'wb').write(b''.join(pages))
print(f'{len(packets)} packets, pre-skip {pre_skip}, {granule} samples, {len(pages)} pages')
