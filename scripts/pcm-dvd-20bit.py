#!/usr/bin/env python3
"""Relabel the DVD LPCM packets of an MPEG-PS file as 20 bit.

FFmpeg's encoder never writes 20 bit DVD LPCM; with the same bytes under a 20 bit header both
decoders parse the 20 bit grouping from identical input. Usage: pcm-dvd-20bit.py IN OUT
"""
import sys

data = bytearray(open(sys.argv[1], "rb").read())
patched, at = 0, data.find(b"\x00\x00\x01\xbd")
while at >= 0:
    sub = at + 9 + data[at + 8]
    if data[at + 6] & 0xC0 == 0x80 and 0xA0 <= data[sub] <= 0xAF:
        data[sub + 5] = (data[sub + 5] & 0x3F) | 0x40
        patched += 1
    at = data.find(b"\x00\x00\x01\xbd", at + 4)
assert patched, "no LPCM packet"
open(sys.argv[2], "wb").write(data)
