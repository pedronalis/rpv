#!/usr/bin/env python3
"""Minimal order-0 ALAC writer used only to build 20/32-bit proof fixtures.

FFmpeg's ALAC encoder only emits 16 and 24 bits. This script writes standards-compliant
compressed ALAC frames with prediction type 0 (no LPC), the adaptive Rice coder, and stereo
weight 0, then wraps them in a minimal MP4 so the FFmpeg CLI can be used as an independent
oracle. It is not part of the player.
"""
import struct, sys

class BitWriter:
    def __init__(self):
        self.bits = []
    def put(self, value, n):
        for i in range(n - 1, -1, -1):
            self.bits.append((value >> i) & 1)
    def align(self):
        while len(self.bits) % 8:
            self.bits.append(0)
    def data(self):
        self.align()
        out = bytearray()
        for i in range(0, len(self.bits), 8):
            byte = 0
            for b in self.bits[i:i+8]:
                byte = (byte << 1) | b
            out.append(byte)
        return bytes(out)

def log2(v):
    return v.bit_length() - 1 if v else 0

def encode_scalar(bw, x, k, wss):
    k = min(k, 14)
    divisor = (1 << k) - 1
    q, r = divmod(x, divisor)
    if q > 8:
        bw.put(0x1FF, 9)
        bw.put(x, wss)
    else:
        if q:
            bw.put((1 << q) - 1, q)
        bw.put(0, 1)
        if k != 1:
            if r > 0:
                bw.put(r + 1, k)
            else:
                bw.put(0, k - 1)

def encode_rice(bw, samples, wss, history_mult=40, initial=10, limit=14):
    history = initial
    sign_modifier = 0
    i = 0
    n = len(samples)
    while i < n:
        k = min(log2((history >> 9) + 3), limit)
        value = samples[i]
        x = 2 * value if value >= 0 else -2 * value - 1
        encode_scalar(bw, x - sign_modifier, k, wss)
        if x > 0xffff:
            history = 0xffff
        else:
            history = history + x * history_mult - ((history * history_mult) >> 9)
        sign_modifier = 0
        i += 1
        if history < 128 and i < n:
            block = 0
            while i < n and samples[i] == 0:
                i += 1
                block += 1
            k2 = min(7 - log2(history) + ((history + 16) >> 6), limit)
            encode_scalar(bw, block, k2, 16)
            sign_modifier = 1 if block <= 0xffff else 0
            history = 0

ELEMENTS = {
    1: [0],
    2: [1],
    3: [0, 1],
    4: [0, 1, 0],
    5: [0, 1, 1],
    6: [0, 1, 1, 0],
    7: [0, 1, 1, 0, 0],
    8: [0, 1, 1, 1, 0],
}
OFFSETS = {
    1: [0],
    2: [0, 1],
    3: [2, 0, 1],
    4: [2, 0, 1, 3],
    5: [2, 0, 1, 3, 4],
    6: [2, 0, 1, 4, 5, 3],
    7: [2, 0, 1, 4, 5, 6, 3],
    8: [2, 6, 7, 0, 1, 4, 5, 3],
}

def encode_frame(channels, samples, bit_depth, frame_length):
    extra_bits = 16 if bit_depth == 32 else 0
    bw = BitWriter()
    ch = 0
    for element in ELEMENTS[channels]:
        element_channels = 2 if element == 1 else 1
        dest = OFFSETS[channels][ch]
        channels_data = [samples[dest + local] for local in range(element_channels)]
        bw.put(element, 3)
        bw.put(0, 4)
        bw.put(0, 12)
        bw.put(1, 1)                 # has frame size
        bw.put(extra_bits >> 3, 2)
        bw.put(0, 1)                 # compressed
        bw.put(len(channels_data[0]), 32)
        bw.put(0, 8)                 # decorrelation shift
        bw.put(0, 8)                 # decorrelation weight
        for _ in range(element_channels):
            bw.put(0, 4)             # prediction type
            bw.put(1, 4)             # LPC quant
            bw.put(4, 3)             # rice history multiplier
            bw.put(0, 5)             # LPC order
        if extra_bits:
            mask = (1 << extra_bits) - 1
            for i in range(len(channels_data[0])):
                for values in channels_data:
                    bw.put(values[i] & mask, extra_bits)
        bps = bit_depth - extra_bits + element_channels - 1
        for values in channels_data:
            base = [v >> extra_bits for v in values] if extra_bits else values
            encode_rice(bw, base, bps)
        ch += element_channels
    bw.put(7, 3)                     # END
    return bw.data()

def make_cookie(bit_depth, channels, rate, frame_length, max_frame):
    return struct.pack(">IBBBBBBHIII",
                       frame_length, 0, bit_depth, 40, 10, 14, channels,
                       255, max_frame, rate * channels * bit_depth, rate)

def box(kind, payload):
    return struct.pack(">I", len(payload) + 8) + kind + payload

def full_box(kind, version, flags, payload):
    return box(kind, bytes([version]) + flags.to_bytes(3, "big") + payload)

def make_mp4(path, channels, rate, bit_depth, samples):
    frame_length = 4096
    frames = []
    for start in range(0, len(samples[0]), frame_length):
        block = [channel[start:start + frame_length] for channel in samples]
        frames.append((len(block[0]), encode_frame(channels, block, bit_depth, frame_length)))
    cookie = make_cookie(bit_depth, channels, rate, frame_length,
                         max(len(frame) for _, frame in frames))
    alac_atom = box(b"alac", b"\0\0\0\0" + cookie)
    sample_rate_fixed = rate << 16
    entry = (
        b"\0" * 6 + struct.pack(">H", 1) + struct.pack(">HH", 0, 0) +
        struct.pack(">I", 0) + struct.pack(">HH", channels, bit_depth) +
        struct.pack(">HH", 0, 0) + struct.pack(">I", sample_rate_fixed) +
        alac_atom
    )
    stsd = full_box(b"stsd", 0, 0, struct.pack(">I", 1) + box(b"alac", entry))
    stts_entries = b"".join(struct.pack(">II", 1, count) for count, _ in frames)
    stts = full_box(b"stts", 0, 0, struct.pack(">I", len(frames)) + stts_entries)
    stsc = full_box(b"stsc", 0, 0, struct.pack(">IIII", 1, 1, len(frames), 1))
    sizes = b"".join(struct.pack(">I", len(frame)) for _, frame in frames)
    stsz = full_box(b"stsz", 0, 0, struct.pack(">II", 0, len(frames)) + sizes)
    stco_placeholder = struct.pack(">I", 0)
    stco = full_box(b"stco", 0, 0, struct.pack(">I", 1) + stco_placeholder)
    stbl = box(b"stbl", stsd + stts + stsc + stsz + stco)
    dref = full_box(b"dref", 0, 0, struct.pack(">I", 1) + full_box(b"url ", 0, 1, b""))
    dinf = box(b"dinf", dref)
    smhd = full_box(b"smhd", 0, 0, struct.pack(">HH", 0, 0))
    minf = box(b"minf", smhd + dinf + stbl)
    mdhd = full_box(b"mdhd", 0, 0, struct.pack(">IIIIHH", 0, 0, rate,
                                               len(samples[0]), 0, 0))
    hdlr = full_box(b"hdlr", 0, 0, struct.pack(">I", 0) + b"soun" + b"\0" * 12 + b"Sound\0")
    mdia = box(b"mdia", mdhd + hdlr + minf)
    matrix = struct.pack(">9I", 0x00010000, 0, 0, 0, 0x00010000, 0, 0, 0, 0x40000000)
    duration = len(samples[0]) * 1000 // rate
    tkhd = full_box(b"tkhd", 0, 7, struct.pack(">IIII", 0, 0, 1, 0) +
                    struct.pack(">I", duration) + b"\0" * 8 +
                    struct.pack(">HHHH", 0, 0, 0x0100, 0) + matrix +
                    struct.pack(">II", 0, 0))
    trak = box(b"trak", tkhd + mdia)
    mvhd = full_box(b"mvhd", 0, 0, struct.pack(">IIII", 0, 0, 1000, duration) +
                    struct.pack(">I", 0x00010000) + struct.pack(">H", 0x0100) +
                    b"\0" * 10 + matrix + b"\0" * 24 + struct.pack(">I", 2))
    moov = box(b"moov", mvhd + trak)
    ftyp = box(b"ftyp", b"M4A " + struct.pack(">I", 0) + b"M4A isom")
    mdat_payload = b"".join(frame for _, frame in frames)
    mdat = box(b"mdat", mdat_payload)
    offset = len(ftyp) + 8
    stco = full_box(b"stco", 0, 0, struct.pack(">II", 1, offset))
    stbl = box(b"stbl", stsd + stts + stsc + stsz + stco)
    minf = box(b"minf", smhd + dinf + stbl)
    mdia = box(b"mdia", mdhd + hdlr + minf)
    trak = box(b"trak", tkhd + mdia)
    moov = box(b"moov", mvhd + trak)
    with open(path, "wb") as output:
        output.write(ftyp + mdat + moov)
    return len(frames)

def read_s32(path):
    data = open(path, "rb").read()
    return list(struct.unpack("<%di" % (len(data) // 4), data))

if __name__ == "__main__":
    source, output, channels, rate, depth = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), int(sys.argv[5])
    flat = read_s32(source)
    if depth == 20:
        flat = [v >> 12 for v in flat]
    samples = [flat[channel::channels] for channel in range(channels)]
    frames = make_mp4(output, channels, rate, depth, samples)
    print(f"{output}: {frames} frames, {len(samples[0])} samples/channel")
