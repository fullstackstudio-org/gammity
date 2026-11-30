#!/usr/bin/env python3
"""Writes three tiny MPEG-TS files with ancillary tracks for scripts/transcode-golden-e2e.sh.

Usage: transcode-e2e-ancillary.py <dir> [seconds]

  <dir>/tt.ts    one teletext stream (PID 0x100): data units with the EBU framing,
  <dir>/dvb.ts   one DVB subtitle stream (PID 0x100): an empty page every 40 ms,
  <dir>/scte.ts  one SCTE-35 stream (PID 0x100): a time_signal section every 2 s.

ffmpeg reads each as a single stream and muxes it (stream copy) into the multi-track source
of the e2e script, which sets the PIDs. The payloads are valid in structure, not meaningful:
the e2e checks that the tracks arrive in the renditions with the same bytes and PIDs.
Python 3 standard library only.
"""

import sys

PID = 0x100
PMT_PID = 0x1000


def crc32_mpeg(data: bytes) -> int:
    crc = 0xFFFFFFFF
    for byte in data:
        crc ^= byte << 24
        for _ in range(8):
            crc = ((crc << 1) ^ 0x04C11DB7) & 0xFFFFFFFF if crc & 0x80000000 else (crc << 1) & 0xFFFFFFFF
    return crc


class Writer:
    def __init__(self):
        self.out = bytearray()
        self.cc = {}

    def packet(self, pid, payload, pusi):
        cc = self.cc.get(pid, 0)
        self.cc[pid] = (cc + 1) & 0x0F
        adaptation = b""
        pad = 184 - len(payload)
        if pad == 1:
            adaptation = b"\x00"
        elif pad > 1:
            # Length byte, flags byte, then stuffing: the packet is always full.
            adaptation = bytes([pad - 1, 0x00]) + b"\xff" * (pad - 2)
        header = bytes([0x47, (0x40 if pusi else 0) | (pid >> 8), pid & 0xFF,
                        (0x30 if adaptation else 0x10) | cc])
        self.out += header + adaptation + payload

    def payload(self, pid, data, pusi_first=True):
        first = True
        while data:
            chunk, data = data[:184], data[184:]
            self.packet(pid, chunk, pusi_first and first)
            first = False

    def section(self, pid, section):
        self.payload(pid, b"\x00" + section)


def psi_section(table_id, ext, body):
    length = 5 + len(body) + 4
    sec = bytes([table_id, 0xB0 | (length >> 8), length & 0xFF, ext >> 8, ext & 0xFF,
                 0xC1, 0x00, 0x00]) + body
    return sec + crc32_mpeg(sec).to_bytes(4, "big")


def pat():
    return psi_section(0x00, 1, bytes([0x00, 0x01, 0xE0 | (PMT_PID >> 8), PMT_PID & 0xFF]))


def pmt(stream_type, descriptors, program_descriptors=b""):
    es = bytes([stream_type, 0xE0 | (PID >> 8), PID & 0xFF, 0xF0 | (len(descriptors) >> 8),
                len(descriptors) & 0xFF]) + descriptors
    head = bytes([0xE0 | (PID >> 8), PID & 0xFF, 0xF0 | (len(program_descriptors) >> 8),
                  len(program_descriptors) & 0xFF]) + program_descriptors
    return psi_section(0x02, 1, head + es)


def pts_bytes(pts):
    return bytes([0x21 | ((pts >> 29) & 0x0E), (pts >> 22) & 0xFF, 0x01 | ((pts >> 14) & 0xFE),
                  (pts >> 7) & 0xFF, 0x01 | ((pts << 1) & 0xFE)])


def pes(stream_id, pts, payload):
    header = bytes([0x80, 0x80, 5]) + pts_bytes(pts)
    length = len(header) + len(payload)
    return b"\x00\x00\x01" + bytes([stream_id]) + length.to_bytes(2, "big") + header + payload


def teletext_payload(n):
    # data_identifier 0x10; one EBU teletext data unit (0x02, 44 bytes): line, framing code
    # 0xE4, magazine/packet address, 40 bytes of text.
    unit = bytes([0xC0 | 0x07 | 0x00, 0xE4, 0x02, 0x15]) + bytes((0x20 + (n + i) % 0x5F) for i in range(40))
    return bytes([0x10, 0x02, len(unit)]) + unit


def dvb_payload(n):
    page = bytes([0x0F, 0x10, 0x00, 0x01, 0x00, 0x02, 0x05, ((n & 0x0F) << 4) | 0x08])
    end = bytes([0x0F, 0x80, 0x00, 0x01, 0x00, 0x00])
    return bytes([0x20, 0x00]) + page + end + b"\xff"


def scte_section(pts):
    command = bytes([0xFE | ((pts >> 32) & 1), (pts >> 24) & 0xFF, (pts >> 16) & 0xFF,
                     (pts >> 8) & 0xFF, pts & 0xFF])
    body = bytes([0x00, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xF0 | (len(command) >> 8), len(command) & 0xFF,
                  0x06]) + command + bytes([0x00, 0x00])
    length = len(body) + 4
    sec = bytes([0xFC, 0x30 | (length >> 8), length & 0xFF]) + body
    return sec + crc32_mpeg(sec).to_bytes(4, "big")


def main():
    out = sys.argv[1]
    seconds = int(sys.argv[2]) if len(sys.argv) > 2 else 14
    frames = seconds * 25
    teletext_desc = bytes([0x56, 5]) + b"eng" + bytes([0x09, 0x00])
    dvb_desc = bytes([0x59, 8]) + b"eng" + bytes([0x10, 0x00, 0x01, 0x00, 0x01])
    # ffmpeg only knows stream type 0x86 as SCTE-35 when the program carries the CUEI
    # registration descriptor.
    cuei = bytes([0x05, 4]) + b"CUEI"

    for name, stype, desc, program_desc in (("tt", 0x06, teletext_desc, b""),
                                            ("dvb", 0x06, dvb_desc, b""),
                                            ("scte", 0x86, b"", cuei)):
        w = Writer()
        for i in range(frames if name != "scte" else seconds // 2):
            if i % 25 == 0 or name == "scte":
                w.section(0, pat())
                w.section(PMT_PID, pmt(stype, desc, program_desc))
            if name == "tt":
                w.payload(PID, pes(0xBD, i * 3600, teletext_payload(i)))
            elif name == "dvb":
                w.payload(PID, pes(0xBD, i * 3600, dvb_payload(i)))
            else:
                w.section(PID, scte_section(i * 2 * 90000))
        with open(f"{out}/{name}.ts", "wb") as f:
            f.write(bytes(w.out))


main()
