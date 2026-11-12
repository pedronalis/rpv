#!/usr/bin/env python3
"""Regenerates the DSD fixtures and FFmpeg's reference decode digests.

FFmpeg has no DSF or DSDIFF muxer and no DSD encoder, so the files are written here from
the format specifications (Sony's DSF 1.01 and Philips' DSDIFF 1.5): a deterministic
second-order sigma-delta modulation of a few sines per channel. `expected.sha256` holds the
SHA-256 of `ffmpeg -i <file> -f f32le -` for every fixture FFmpeg can decode.

    python3 generate.py            # fixtures and digests (needs /usr/bin/ffmpeg)
    python3 generate.py --long 60 out.dsf   # a long stereo DSD64 file with a cover picture,
                                            # one modulated second repeated, for playback checks
"""

import hashlib
import math
import os
import struct
import subprocess
import sys

DSD64 = 2_822_400


def modulate(seconds, rate, channel, seed=None):
    """Second-order sigma-delta bits (0/1) of channel `channel`'s test signal, or of
    pseudo-random noise when `seed` is given (incompressible for WavPack's copy mode)."""
    count = int(seconds * rate)
    if seed is not None:
        state = seed
        bits = []
        for _ in range(count):
            state = (state * 6364136223846793005 + 1442695040888963407) % (1 << 64)
            bits.append(state >> 63)
        return bits
    f1 = 1000.0 * (channel + 1) + 300.0
    f2 = 170.0 * (channel + 2)
    i1 = i2 = 0.0
    y = 1.0
    bits = []
    step = 2.0 * math.pi / rate
    for n in range(count):
        x = 0.35 * math.sin(f1 * step * n) + 0.12 * math.sin(f2 * step * n)
        i1 += x - y
        i2 += i1 - y
        y = 1.0 if i2 >= 0.0 else -1.0
        bits.append(1 if y > 0 else 0)
    return bits


def pack(bits, lsb_first):
    """Bytes of `bits`, eight per byte, the last one zero padded."""
    out = bytearray((len(bits) + 7) // 8)
    for i, bit in enumerate(bits):
        if bit:
            shift = i % 8 if lsb_first else 7 - i % 8
            out[i // 8] |= 1 << shift
    return bytes(out)


def syncsafe(n):
    return bytes([(n >> 21) & 0x7F, (n >> 14) & 0x7F, (n >> 7) & 0x7F, n & 0x7F])


def jpeg():
    """A 16x16 JPEG from FFmpeg's encoder, the usual kind of embedded cover."""
    return subprocess.run(
        ["/usr/bin/ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i",
         "color=c=0x3060c0:s=16x16", "-frames:v", "1", "-f", "mjpeg", "-"],
        check=True, capture_output=True,
    ).stdout


def id3(title, cover=False):
    """An ID3v2.3 tag with a title and optionally a front cover picture."""
    frames = b""
    text = b"\0" + title.encode()
    frames += b"TIT2" + struct.pack(">I", len(text)) + b"\0\0" + text
    if cover:
        body = b"\0image/jpeg\0\x03\0" + jpeg()
        frames += b"APIC" + struct.pack(">I", len(body)) + b"\0\0" + body
    return b"ID3\x03\0\0" + syncsafe(len(frames)) + frames


def dsf(channel_type, channels, rate, lsb_first, seconds, extra_bits=0, tag=None, seed=None,
        repeat=1):
    """A DSF file: per-channel 4096 byte blocks, the final group zero padded."""
    block = 4096
    planes = []
    for ch in range(channels):
        bits = modulate(seconds, rate, ch, None if seed is None else seed + ch)
        bits += bits[:extra_bits]
        planes.append(pack(bits, lsb_first) * repeat)
    samples = (int(seconds * rate) + extra_bits) * repeat
    groups = (len(planes[0]) + block - 1) // block
    data = bytearray()
    for g in range(groups):
        for plane in planes:
            part = plane[g * block : (g + 1) * block]
            data += part + bytes(block - len(part))
    fmt = b"fmt " + struct.pack(
        "<QIIIIIIQII", 52, 1, 0, channel_type, channels, rate, 1 if lsb_first else 8,
        samples, block, 0,
    )
    body = b"data" + struct.pack("<Q", 12 + len(data)) + bytes(data)
    total = 28 + len(fmt) + len(body) + (len(tag) if tag else 0)
    meta = 28 + len(fmt) + len(body) if tag else 0
    head = b"DSD " + struct.pack("<QQQ", 28, total, meta)
    return head + fmt + body + (tag or b"")


def chunk64(kind, data):
    pad = b"\0" if len(data) % 2 else b""
    return kind + struct.pack(">Q", len(data)) + data + pad


def dff(ids, rate, seconds, trailing=b"", odd=0, compression=b"DSD ", body=None):
    """A DSDIFF file with byte-interleaved channels, most significant bit first."""
    channels = len(ids)
    if body is None:
        planes = [pack(modulate(seconds, rate, ch), False) for ch in range(channels)]
        body = bytearray()
        for i in range(len(planes[0])):
            for plane in planes:
                body.append(plane[i])
        body = bytes(body) + bytes(range(1, odd + 1))
        sound = chunk64(b"DSD ", body)
    else:
        sound = body
    prop = b"SND " + chunk64(b"FS  ", struct.pack(">I", rate))
    prop += chunk64(b"CHNL", struct.pack(">H", channels) + b"".join(ids))
    prop += chunk64(b"CMPR", compression + b"\x0eDST Encoded\0" if compression == b"DST " else compression + b"\x0enot compressed\0")
    prop += chunk64(b"ABSS", struct.pack(">HBBI", 0, 1, 2, 0))
    prop += chunk64(b"LSCO", struct.pack(">H", 0 if channels == 2 else 0xFFFF))
    form = b"DSD " + chunk64(b"FVER", struct.pack(">I", 0x01050000)) + chunk64(b"PROP", prop)
    form += sound + trailing
    return b"FRM8" + struct.pack(">Q", len(form)) + form


def fixtures():
    stereo = [b"SLFT", b"SRGT"]
    six = [b"MLFT", b"MRGT", b"C   ", b"LFE ", b"LS  ", b"RS  "]
    diin = chunk64(b"DIIN", chunk64(b"DITI", struct.pack(">I", 5) + b"title"))
    dst_body = chunk64(
        b"DST ",
        chunk64(b"FRTE", struct.pack(">IH", 2, 75)) + chunk64(b"DSTF", b"\x00" * 40) * 2,
    )
    return {
        # LSB first, the last block group zero padded and trimmed by the sample count.
        "stereo-lsbf.dsf": dsf(2, 2, DSD64, True, 0.06),
        # MSB first and a sample count that is not a whole number of bytes.
        "mono-msbf.dsf": dsf(1, 1, DSD64, False, 0.03, extra_bits=5),
        "surround51.dsf": dsf(7, 6, DSD64, True, 0.02),
        # DSD128 filling exactly two block groups: no trimming.
        "dsd128-exact.dsf": dsf(2, 2, 2 * DSD64, True, 2 * 4096 * 8 / (2 * DSD64)),
        "tagged.dsf": dsf(2, 2, DSD64, True, 0.02, tag=id3("tone")),
        "cover.dsf": dsf(2, 2, DSD64, True, 0.02, tag=id3("tone", cover=True)),
        "noise.dsf": dsf(2, 2, DSD64, True, 0.02, seed=0x5250_5644),
        "stereo.dff": dff(stereo, DSD64, 0.05, trailing=diin),
        "mono.dff": dff([b"C   "], DSD64, 0.03),
        "surround51.dff": dff(six, DSD64, 0.02),
        # A body that ends one byte into a sample: FFmpeg drops the partial sample.
        "odd.dff": dff(stereo, DSD64, 0.02, odd=1),
        "dst.dff": dff(stereo, DSD64, 0, compression=b"DST ", body=dst_body),
    }


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--long":
        repeat = int(sys.argv[2])
        with open(sys.argv[3], "wb") as out:
            out.write(dsf(2, 2, DSD64, True, 1.0, tag=id3("long", cover=True), repeat=repeat))
        return
    here = os.path.dirname(os.path.abspath(__file__))
    lines = []
    for name, data in fixtures().items():
        path = os.path.join(here, name)
        with open(path, "wb") as out:
            out.write(data)
        if name.startswith("dst"):
            continue
        pcm = subprocess.run(
            ["/usr/bin/ffmpeg", "-v", "error", "-nostdin", "-threads", "1", "-i", path,
             "-f", "f32le", "-"],
            check=True, capture_output=True,
        ).stdout
        lines.append(f"{name} {hashlib.sha256(pcm).hexdigest()} {len(pcm) // 4}")
    with open(os.path.join(here, "expected.sha256"), "w") as out:
        out.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
