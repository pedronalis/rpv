#!/usr/bin/env python3
"""Writes the synthetic 16-bit PCM ASF regressions.

compressed-payload: the first data packet holds a compressed payload (replicated data size
1) that its sub-payload fills exactly, followed by a regular payload in the same packet; a
second packet holds one more regular payload.

embedded-stream: stream 1 is declared only by a Stream Properties object embedded in its
Extended Stream Properties object (inside the Header Extension); stream 2 is a regular
top-level stream. One packet carries a payload for each.

Usage: python3 synthetic.py compressed-payload > compressed-payload.asf
       python3 synthetic.py embedded-stream > embedded-stream.asf
"""
import struct
import sys

HEADER = bytes.fromhex("3026b2758e66cf11a6d900aa0062ce6c")
FILE = bytes.fromhex("a1dcab8c47a9cf118ee400c00c205365")
STREAM = bytes.fromhex("9107dcb7b7a9cf118ee600c00c205365")
AUDIO = bytes.fromhex("409e69f84d5bcf11a8fd00805f5c442b")
NO_CONCEALMENT = bytes.fromhex("4052d1861d31d011a3a400a0c90348f6")
DATA = bytes.fromhex("3626b2758e66cf11a6d900aa0062ce6c")
HEADER_EXTENSION = bytes.fromhex("b503bf5f2ea9cf118ee300c00c205365")
HEADER_EXTENSION_RESERVED = bytes.fromhex("11d2d3abbaa9cf118ee600c00c205365")
EXT_STREAM = bytes.fromhex("cba5e61472c6324383 99a96952065b5a".replace(" ", ""))
PACKET = 200


def obj(guid, body):
    return guid + struct.pack("<Q", 24 + len(body)) + body


def fill(seed, n):
    return bytes((seed * 31 + i * 7) & 0xFF for i in range(n))


def packet(send_time, payloads):
    # Error correction (0x82 00 00), multiple payloads + byte padding length, property
    # 0x5d: byte replicated length, dword offset, byte object number, byte stream number.
    body = b"".join(payloads)
    head = 3 + 2 + 1 + 6 + 1
    pad = PACKET - head - len(body)
    assert pad >= 0
    out = bytes([0x82, 0, 0, 0x09, 0x5D, pad]) + struct.pack("<IH", send_time, 0)
    out += bytes([0x80 | len(payloads)]) + body + bytes(pad)
    assert len(out) == PACKET
    return out


def regular(obj_num, pts, data, stream=1):
    return (bytes([0x80 | stream, obj_num]) + struct.pack("<IB", 0, 8)
            + struct.pack("<II", len(data), pts) + struct.pack("<H", len(data)) + data)


def compressed(obj_num, pts, delta, subs):
    body = b"".join(bytes([len(s)]) + s for s in subs)
    return (bytes([0x81, obj_num]) + struct.pack("<IB", pts, 1) + bytes([delta])
            + struct.pack("<H", len(body)) + body)


def stream_properties(number):
    wave = struct.pack("<HHIIHHH", 1, 1, 8000, 16000, 2, 16, 0)
    return obj(STREAM, AUDIO + NO_CONCEALMENT
               + struct.pack("<QIIHI", 0, len(wave), 0, number, 0) + wave)


def ext_stream(number, embedded):
    body = struct.pack("<QQIIIIIIIIHHQHH", 0, 0, 16000, 0, 0, 0, 0, 0, 0, 0, number, 0, 0, 0, 0)
    return obj(EXT_STREAM, body + embedded)


def asf(objects, packets):
    data = DATA + struct.pack("<Q", 24 + 26 + PACKET * len(packets)) + bytes(16)
    data += struct.pack("<QH", len(packets), 0x0101) + b"".join(packets)
    body_len = sum(len(o) for o in objects)
    total = 30 + 104 + body_len + len(data)
    file_body = (bytes(16) + struct.pack("<QQQQQIIIIII", total, 0, len(packets), 1_300_000, 0,
                 0, 0, 0x02, PACKET, PACKET, 128_000))
    header = obj(FILE, file_body) + b"".join(objects)
    out = HEADER + struct.pack("<QIBB", 30 + len(header), 1 + len(objects), 1, 2) + header + data
    assert len(out) == total
    return out


kind = sys.argv[1]
if kind == "compressed-payload":
    out = asf([stream_properties(1)], [
        packet(100, [compressed(0, 100, 10, [fill(1, 40)]), regular(1, 110, fill(2, 60))]),
        packet(120, [regular(2, 120, fill(3, 50))]),
    ])
elif kind == "embedded-stream":
    extension = HEADER_EXTENSION_RESERVED + struct.pack("<H", 6)
    inner = ext_stream(1, stream_properties(1))
    extension += struct.pack("<I", len(inner)) + inner
    out = asf([obj(HEADER_EXTENSION, extension), stream_properties(2)], [
        packet(100, [regular(0, 100, fill(4, 30), stream=1), regular(0, 100, fill(5, 20), stream=2)]),
    ])
else:
    sys.exit(f"unknown fixture {kind}")
sys.stdout.buffer.write(out)
