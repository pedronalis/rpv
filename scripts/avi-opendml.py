#!/usr/bin/env python3
"""Rewrite a simple AVI as a two-segment OpenDML file with indx/ix## indexes.

The media chunks are preserved byte for byte; only the container is rebuilt so the
demuxer gets a real AVIX segment, a super index and standard chunk indexes to follow.
"""
import struct
import sys


def u32(value):
    return struct.pack("<I", value)


def u64(value):
    return struct.pack("<Q", value)


def chunk(tag, data):
    out = tag + u32(len(data)) + data
    return out + (b"\0" if len(data) & 1 else b"")


def chunks(data, at, end):
    while at + 8 <= end:
        tag = data[at : at + 4]
        size = struct.unpack_from("<I", data, at + 4)[0]
        yield at, tag, size
        at += 8 + size + (size & 1)


def patch_super(out, at, paths):
    data = at + 8
    stream_tag = bytes(out[data + 8 : data + 12])
    count = struct.unpack_from("<I", out, data + 4)[0]
    for k in range(count):
        offset, size = paths[(stream_tag, k)]
        entry = data + 24 + k * 16
        struct.pack_into("<QII", out, entry, offset, size, 0)


def main(src, dst):
    data = open(src, "rb").read()
    hdrl_start = hdrl_end = None
    for at, tag, size in chunks(data, 12, len(data)):
        if tag == b"LIST" and data[at + 8 : at + 12] == b"hdrl":
            hdrl_start, hdrl_end = at, at + 8 + size
            break
    assert hdrl_start is not None
    movi_at = movi_end = None
    for at, tag, size in chunks(data, hdrl_end, len(data)):
        if tag == b"LIST" and data[at + 8 : at + 12] == b"movi":
            movi_at, movi_end = at + 12, at + 8 + size
            break
    media = [
        (tag, data[at + 8 : at + 8 + size])
        for at, tag, size in chunks(data, movi_at, movi_end)
    ]

    def rebuild_hdrl():
        body = bytearray()
        for at, tag, size in chunks(data, hdrl_start + 12, hdrl_end):
            if tag == b"LIST" and data[at + 8 : at + 12] == b"strl":
                strl = bytearray(data[at + 12 : at + 8 + size])
                stream_tag = b"00dc"
                for a2, t2, _ in chunks(data, at + 12, at + 8 + size):
                    if t2 == b"strh" and data[a2 + 8 : a2 + 12] == b"auds":
                        stream_tag = b"01wb"
                index = bytearray(24 + 2 * 16)
                struct.pack_into("<HBBII", index, 0, 4, 0, 0, 2, 0)
                index[8:12] = stream_tag
                strl += chunk(b"indx", bytes(index))
                body += chunk(b"LIST", b"strl" + bytes(strl))
            else:
                body += data[at : at + 8 + size + (size & 1)]
        return chunk(b"LIST", b"hdrl" + bytes(body))

    hdrl = rebuild_hdrl()
    half = len(media) // 2
    segments = [media[:half], media[half:]]

    def build_movi(items):
        body = bytearray(b"movi")
        heads = []
        for tag, payload in items:
            heads.append((len(body), tag, len(payload)))
            body += chunk(tag, payload)
        return body, heads

    movi1, heads1 = build_movi(segments[0])
    movi2, heads2 = build_movi(segments[1])
    streams = sorted({tag for tag, _ in media})

    def make_ix(base, heads, stream_tag):
        entries = [(h, s) for h, tag, s in heads if tag == stream_tag]
        out = bytearray(24)
        struct.pack_into("<HBBII", out, 0, 2, 0, 1, len(entries), 0)
        out[8:12] = stream_tag
        struct.pack_into("<Q", out, 12, base)
        for header, size in entries:
            out += u32(header + 8) + u32(size)
        return bytes(out)

    base1 = 12 + len(hdrl) + 8
    ix1 = {s: make_ix(base1, heads1, s) for s in streams}
    tail1 = b"".join(chunk(b"ix%02d" % i, ix1[s]) for i, s in enumerate(streams))
    body1 = b"AVI " + hdrl + chunk(b"LIST", bytes(movi1)) + tail1
    riff1_len = 8 + len(body1)
    base2 = riff1_len + 12 + 8
    ix2 = {s: make_ix(base2, heads2, s) for s in streams}
    body2 = (
        b"AVIX"
        + chunk(b"LIST", bytes(movi2))
        + b"".join(chunk(b"ix%02d" % i, ix2[s]) for i, s in enumerate(streams))
    )
    out = bytearray(b"RIFF" + u32(len(body1)) + body1 + b"RIFF" + u32(len(body2)) + body2)

    ix1_start = 12 + len(hdrl) + len(chunk(b"LIST", bytes(movi1)))
    ix2_start = riff1_len + 12 + len(chunk(b"LIST", bytes(movi2)))
    paths = {}
    at = ix1_start
    for i, s in enumerate(streams):
        size = len(chunk(b"ix%02d" % i, ix1[s]))
        paths[(s, 0)] = (at, size)
        at += size
    at = ix2_start
    for i, s in enumerate(streams):
        size = len(chunk(b"ix%02d" % i, ix2[s]))
        paths[(s, 1)] = (at, size)
        at += size

    for at, tag, size in chunks(bytes(out), 12, 12 + len(hdrl)):
        if tag == b"indx":
            patch_super(out, at, paths)
        elif tag == b"LIST" and out[at + 8 : at + 12] == b"strl":
            for a2, t2, _ in chunks(bytes(out), at + 12, at + 8 + size):
                if t2 == b"indx":
                    patch_super(out, a2, paths)
    open(dst, "wb").write(out)


main(sys.argv[1], sys.argv[2])
