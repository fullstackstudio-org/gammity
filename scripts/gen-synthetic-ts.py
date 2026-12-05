#!/usr/bin/env python3
"""Writes a synthetic single-program TS: PAT, PMT, one H.264 PID (256) with random payload and the
PCR on it. Needs no ffmpeg. For load and memory measurements, not for decoding.

    scripts/gen-synthetic-ts.py OUT.ts [MBIT_PER_S=8] [SECONDS=20]
"""
import random
import struct
import sys


def crc32_mpeg(d):
    c = 0xFFFFFFFF
    for b in d:
        c ^= b << 24
        for _ in range(8):
            c = ((c << 1) ^ 0x04C11DB7) & 0xFFFFFFFF if c & 0x80000000 else (c << 1) & 0xFFFFFFFF
    return c


def section(tid, ext, body):
    l = len(body) + 5 + 4
    h = bytes([tid, 0xB0 | (l >> 8), l & 255]) + struct.pack('>HBBB', ext, 0xC1, 0, 0) + body
    return h + struct.pack('>I', crc32_mpeg(h))


cc = {}


def pkt(pid, payload, pusi=False, pcr=None):
    c = cc.get(pid, 0)
    af = b''
    if pcr is not None:
        base = pcr // 300
        ext = pcr % 300
        af = bytes([7, 0x10]) + ((base << 15) | (0x3F << 9) | ext).to_bytes(6, 'big')
    room = 184 - len(af)
    if len(payload) < room:
        pad = room - len(payload)
        if af:
            af = bytes([af[0] + pad]) + af[1:] + b'\xff' * pad
        else:
            af = bytes([pad - 1]) + (b'\x00' + b'\xff' * (pad - 2) if pad >= 2 else b'')
    payload = payload[:184 - len(af)]
    afc = 3 if af else 1
    h = bytes([0x47, (0x40 if pusi else 0) | (pid >> 8), pid & 255, (afc << 4) | c])
    cc[pid] = (c + 1) & 15
    p = h + af + payload
    assert len(p) == 188, (len(p), len(af))
    return p


pat = section(0, 1, struct.pack('>HH', 1, 0xE000 | 4096))
pmt = section(2, 1, struct.pack('>HH', 0xE000 | 256, 0xF000) + bytes([0x1b]) + struct.pack('>HH', 0xE000 | 256, 0xF000))
out_path = sys.argv[1]
bitrate = int(float(sys.argv[2]) * 1_000_000) if len(sys.argv) > 2 else 8_000_000
seconds = int(sys.argv[3]) if len(sys.argv) > 3 else 20
per_sec = bitrate // 8 // 188
n = per_sec * seconds
out = bytearray()
rng = random.Random(1)
for i in range(n):
    t = i / per_sec
    if i % 500 == 0:
        out += pkt(0, b'\x00' + pat, True)
        out += pkt(4096, b'\x00' + pmt, True)
    pcr = int(t * 27_000_000) + 27_000_000
    if i % 100 == 0:
        pts = int(t * 90000) + 90000
        pes = b'\x00\x00\x01\xe0\x00\x00\x80\x80\x05' + bytes([0x21 | ((pts >> 29) & 0xE), (pts >> 22) & 255, ((pts >> 14) & 0xFE) | 1, (pts >> 7) & 255, ((pts << 1) & 0xFE) | 1])
        out += pkt(256, pes + rng.randbytes(150), True, pcr)
    else:
        out += pkt(256, rng.randbytes(184))
with open(out_path, 'wb') as f:
    f.write(out)
print(f'{out_path}: {len(out)} bytes')
