"""Regenerates the AMR fixtures from synthetic speech-like signals.

The encoders are the system's 3GPP reference implementations through ctypes:
libopencore-amrnb (AMR-NB, with DTX) and libvo-amrwbenc (AMR-WB, with DTX). The signal is
a source-filter vowel synthesiser (a glottal pulse train with a moving pitch through three
to five formant resonators, syllable envelopes and fricative noise bursts), so the pitch
predictor, the LSF quantiser and the gain predictors all see speech-like material.

Outputs, all in the RFC 4867 storage format unless stated:
  nb-<mode>.amr / wb-<mode>.awb  every speech mode, 2 s each
  nb-switch.amr / wb-switch.awb  the mode changes every few frames, 6 s
  nb-loud.amr / wb-loud.awb      clipped, four times louder speech (synthesis overflow)
  nb-lossy.amr / wb-lossy.awb    the switch stream with bad-quality frames, NO_DATA frames
                                 and reserved frame types spliced in
  nb-dtx.amr / wb-dtx.awb        DTX on: speech, background noise and near silence, so the
                                 stream carries SID_FIRST, SID_UPDATE and NO_DATA frames
  nb-dtx.ref / wb-dtx.ref        per-frame RMS (dB re full scale) of the DTX streams as
                                 decoded by the fixed-point reference decoders
                                 (libopencore-amrnb, libopencore-amrwb). The NB levels
                                 come from opencore-amr 0.1.6 built from source
                                 (`AMRNB_DECODER`, see generate.sh): Fedora's packaged
                                 0.1.6 binary plays some comfort noise frames up to 6 dB
                                 louder than the same source built here at -O0 or -O2.
  nb-multi.3gp / wb-multi.3gp    the switch stream in a 3GP file with five frames per sample
  nb-single.3gp / wb-single.3gp  the same with one frame per sample
  nb-lossy-multi.3gp / wb-lossy-multi.3gp  the lossy stream with five frames per sample, so
                                 an error ends a sample early

Run `sh generate.sh`; `sha256sum --check SHA256SUMS` pins the committed bytes.
"""

import ctypes
import math
import os
import struct
import sys

NB_SIZES = [13, 14, 16, 18, 20, 21, 27, 32, 6, 1, 1, 1, 1, 1, 1, 1]
WB_SIZES = [18, 24, 33, 37, 41, 47, 51, 59, 61, 6, 1, 1, 1, 1, 1, 1]
NB_NAMES = ['4k75', '5k15', '5k9', '6k7', '7k4', '7k95', '10k2', '12k2']
WB_NAMES = ['6k60', '8k85', '12k65', '14k25', '15k85', '18k25', '19k85', '23k05', '23k85']


class Lcg:
    """Deterministic noise, independent of Python's random module."""

    def __init__(self, seed):
        self.state = seed & 0xFFFFFFFF

    def uniform(self):
        self.state = (self.state * 1664525 + 1013904223) & 0xFFFFFFFF
        return self.state / 2147483648.0 - 1.0


def resonator(freq, bandwidth, rate):
    r = math.exp(-math.pi * bandwidth / rate)
    return 2 * r * math.cos(2 * math.pi * freq / rate), -r * r, 1 - r


VOWELS = [  # formant frequencies (Hz): a, i, u, e, o
    (730, 1090, 2440, 3400, 4300),
    (270, 2290, 3010, 3600, 4500),
    (300, 870, 2240, 3300, 4400),
    (530, 1840, 2480, 3500, 4600),
    (570, 840, 2410, 3350, 4250),
]


def speech(rate, seconds, seed, gain=1.0):
    """Voiced syllables with fricatives; returns floats in about [-1, 1]."""
    noise = Lcg(seed)
    count = int(rate * seconds)
    formants = 5 if rate > 8000 else 3
    state = [[0.0, 0.0] for _ in range(formants)]
    out = []
    phase = 0.0
    for n in range(count):
        t = n / rate
        f0 = 120 + 35 * math.sin(2 * math.pi * 0.7 * t + seed) + 15 * math.sin(2 * math.pi * 3.1 * t)
        phase += f0 / rate
        if phase >= 1.0:
            phase -= 1.0
        # Rosenberg-like glottal pulse: opening ramp, closing fall, closed phase.
        if phase < 0.4:
            source = 0.5 * (1 - math.cos(math.pi * phase / 0.4))
        elif phase < 0.6:
            source = math.cos(0.5 * math.pi * (phase - 0.4) / 0.2)
        else:
            source = 0.0
        source = source - 0.35 + 0.02 * noise.uniform()
        syllable = (t * 4.0) % 1.0
        envelope = math.sin(math.pi * min(syllable / 0.8, 1.0)) ** 0.5 if syllable < 0.8 else 0.0
        vowel = VOWELS[int(t * 4.0 + seed) % len(VOWELS)]
        voiced = source * envelope
        for k in range(formants):
            a1, a2, g = resonator(vowel[k], 60 + 40 * k, rate)
            y = g * voiced + a1 * state[k][0] + a2 * state[k][1]
            state[k][1] = state[k][0]
            state[k][0] = y
            voiced = y if k == 0 else voiced
        sample = sum(s[0] * (0.9 ** k) for k, s in enumerate(state))
        # Fricative bursts in the gaps between syllables.
        if 0.8 <= syllable < 0.95:
            sample += 0.08 * noise.uniform() * math.sin(math.pi * (syllable - 0.8) / 0.15)
        out.append(gain * 0.9 * sample)
    return out


def background(rate, seconds, seed, level):
    noise = Lcg(seed)
    prev = 0.0
    out = []
    for _ in range(int(rate * seconds)):
        prev = 0.9 * prev + 0.1 * noise.uniform()
        out.append(level * prev * 4)
    return out


def to_pcm(samples):
    return [max(-32768, min(32767, int(round(s * 32767)))) for s in samples]


class NbEncoder:
    def __init__(self, dtx):
        self.lib = ctypes.CDLL('libopencore-amrnb.so.0')
        self.lib.Encoder_Interface_init.restype = ctypes.c_void_p
        self.lib.Encoder_Interface_Encode.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_short),
                                                      ctypes.c_char_p, ctypes.c_int]
        self.lib.Encoder_Interface_exit.argtypes = [ctypes.c_void_p]
        self.state = self.lib.Encoder_Interface_init(1 if dtx else 0)

    def encode(self, mode, pcm):
        speech = (ctypes.c_short * 160)(*pcm)
        out = ctypes.create_string_buffer(64)
        size = self.lib.Encoder_Interface_Encode(self.state, mode, speech, out, 0)
        return out.raw[:size]

    def close(self):
        self.lib.Encoder_Interface_exit(self.state)


class WbEncoder:
    def __init__(self, dtx):
        self.lib = ctypes.CDLL('libvo-amrwbenc.so.0')
        self.lib.E_IF_init.restype = ctypes.c_void_p
        self.lib.E_IF_encode.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_short),
                                         ctypes.c_char_p, ctypes.c_int]
        self.lib.E_IF_exit.argtypes = [ctypes.c_void_p]
        self.state = self.lib.E_IF_init()
        self.dtx = 1 if dtx else 0

    def encode(self, mode, pcm):
        speech = (ctypes.c_short * 320)(*pcm)
        out = ctypes.create_string_buffer(64)
        size = self.lib.E_IF_encode(self.state, mode, speech, out, self.dtx)
        return out.raw[:size]

    def close(self):
        self.lib.E_IF_exit(self.state)


def encode(wide, pcm, modes, dtx=False):
    """Frames of `pcm`; `modes(i)` gives the mode of frame i."""
    encoder = WbEncoder(dtx) if wide else NbEncoder(dtx)
    step = 320 if wide else 160
    frames = []
    for i in range(len(pcm) // step):
        frames.append(encoder.encode(modes(i), pcm[i * step:(i + 1) * step]))
    encoder.close()
    return frames


def write_storage(path, wide, frames):
    with open(path, 'wb') as f:
        f.write(b'#!AMR-WB\n' if wide else b'#!AMR\n')
        for frame in frames:
            f.write(frame)


def switch_modes(count, seed):
    order = Lcg(seed)
    def mode(i):
        block = i // 7
        return int((order.uniform() + 1) * 1000) % count if block == 0 else (block * 5 + seed) % count
    return mode


def lossy(frames, wide):
    """Bad-quality frames, NO_DATA frames and reserved frame types spliced into `frames`."""
    out = []
    for i, frame in enumerate(frames):
        if i % 11 == 5:
            out.append(bytes([0x7C]))                    # NO_DATA, quality bit set
        elif i % 13 == 7:
            out.append(bytes([frame[0] & ~0x04]) + frame[1:])  # quality bit cleared
        elif i == 40:
            out.append(bytes([(10 << 3) | 0x04]))       # reserved type, good quality
        elif i == 61:
            out.append(bytes([(12 << 3)]))              # reserved type, bad quality
        elif wide and i == 77:
            out.append(bytes([(14 << 3) | 0x04]))       # speech lost
        else:
            out.append(frame)
    return out


def reference_rms(wide, frames):
    """Per-frame RMS in dB of the fixed-point reference decoder's output."""
    if wide:
        lib = ctypes.CDLL('libopencore-amrwb.so.0')
        lib.D_IF_init.restype = ctypes.c_void_p
        lib.D_IF_decode.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_short), ctypes.c_int]
        state = lib.D_IF_init()
        decode, count = lib.D_IF_decode, 320
    else:
        lib = ctypes.CDLL(os.environ.get('AMRNB_DECODER', 'libopencore-amrnb.so.0'))
        lib.Decoder_Interface_init.restype = ctypes.c_void_p
        lib.Decoder_Interface_Decode.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_short),
                                                 ctypes.c_int]
        state = lib.Decoder_Interface_init()
        decode, count = lib.Decoder_Interface_Decode, 160
    lines = []
    for frame in frames:
        out = (ctypes.c_short * count)()
        decode(state, frame + bytes(64), out, 0)
        energy = sum(float(s) * s for s in out) / count
        rms = 10 * math.log10(energy / (32768.0 * 32768.0)) if energy > 0 else -200.0
        lines.append(f'{(frame[0] >> 3) & 15} {rms:.3f}')
    return '\n'.join(lines) + '\n'


def box(kind, payload):
    return struct.pack('>I', 8 + len(payload)) + kind + payload


def full_box(kind, version, flags, payload):
    return box(kind, struct.pack('>I', (version << 24) | flags) + payload)


def write_3gp(path, wide, frames, per_sample):
    """A minimal 3GP file: one AMR track whose samples hold `per_sample` frames each."""
    rate = 16000 if wide else 8000
    step = 320 if wide else 160
    samples = [b''.join(frames[i:i + per_sample]) for i in range(0, len(frames), per_sample)]
    durations = [step * len(frames[i:i + per_sample]) for i in range(0, len(frames), per_sample)]
    total = sum(durations)
    ftyp = box(b'ftyp', b'3gp4' + struct.pack('>I', 0x200) + b'isom3gp4')
    mdat_payload = b''.join(samples)
    stts_entries = []
    for d in durations:
        if stts_entries and stts_entries[-1][1] == d:
            stts_entries[-1][0] += 1
        else:
            stts_entries.append([1, d])
    damr = box(b'damr', b'rpv ' + bytes([0]) + struct.pack('>H', 0x83FF) + bytes([0, per_sample]))
    entry = (bytes(6) + struct.pack('>H', 1) + bytes(8) + struct.pack('>HHHH', 2, 16, 0, 0)
             + struct.pack('>I', rate << 16) + damr)
    stsd = full_box(b'stsd', 0, 0, struct.pack('>I', 1) + box(b'sawb' if wide else b'samr', entry))
    stts = full_box(b'stts', 0, 0, struct.pack('>I', len(stts_entries)) +
                    b''.join(struct.pack('>II', c, d) for c, d in stts_entries))
    stsc = full_box(b'stsc', 0, 0, struct.pack('>IIII', 1, 1, len(samples), 1))
    stsz = full_box(b'stsz', 0, 0, struct.pack('>II', 0, len(samples)) +
                    b''.join(struct.pack('>I', len(s)) for s in samples))

    def moov(chunk_offset):
        stco = full_box(b'stco', 0, 0, struct.pack('>II', 1, chunk_offset))
        stbl = box(b'stbl', stsd + stts + stsc + stsz + stco)
        dref = full_box(b'dref', 0, 0, struct.pack('>I', 1) + full_box(b'url ', 0, 1, b''))
        minf = box(b'minf', full_box(b'smhd', 0, 0, bytes(4)) + box(b'dinf', dref) + stbl)
        hdlr = full_box(b'hdlr', 0, 0, bytes(4) + b'soun' + bytes(12) + b'SoundHandler\0')
        mdhd = full_box(b'mdhd', 0, 0, struct.pack('>IIII', 0, 0, rate, total) + struct.pack('>HH', 0x55C4, 0))
        mdia = box(b'mdia', mdhd + hdlr + minf)
        matrix = struct.pack('>9I', 0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000)
        tkhd = full_box(b'tkhd', 0, 7, struct.pack('>IIIII', 0, 0, 1, 0, total * 1000 // rate) + bytes(8)
                        + struct.pack('>HHHH', 0, 0, 0x100, 0) + matrix + struct.pack('>II', 0, 0))
        trak = box(b'trak', tkhd + mdia)
        mvhd = full_box(b'mvhd', 0, 0, struct.pack('>IIII', 0, 0, 1000, total * 1000 // rate)
                        + struct.pack('>IH', 0x10000, 0x100) + bytes(10) + matrix + bytes(24)
                        + struct.pack('>I', 2))
        return box(b'moov', mvhd + trak)

    size = len(moov(0))
    offset = len(ftyp) + size + 8
    data = ftyp + moov(offset) + box(b'mdat', mdat_payload)
    with open(path, 'wb') as f:
        f.write(data)


def main():
    outputs = {}
    for wide in (False, True):
        rate = 16000 if wide else 8000
        names = WB_NAMES if wide else NB_NAMES
        prefix = 'wb' if wide else 'nb'
        ext = 'awb' if wide else 'amr'
        pcm = to_pcm(speech(rate, 2.0, 1))
        for mode, name in enumerate(names):
            write_storage(f'{prefix}-{name}.{ext}', wide, encode(wide, pcm, lambda i, m=mode: m))
        switch_pcm = to_pcm(speech(rate, 6.0, 2))
        switch = encode(wide, switch_pcm, switch_modes(len(names), 3))
        write_storage(f'{prefix}-switch.{ext}', wide, switch)
        loud = to_pcm(speech(rate, 2.0, 4, gain=4.0))
        write_storage(f'{prefix}-loud.{ext}', wide, encode(wide, loud, switch_modes(len(names), 5)))
        write_storage(f'{prefix}-lossy.{ext}', wide, lossy(switch, wide))
        dtx_pcm = to_pcm(speech(rate, 1.5, 6) + background(rate, 2.0, 7, 0.003) + speech(rate, 1.0, 8)
                         + background(rate, 1.5, 9, 0.0002) + speech(rate, 1.0, 10) + background(rate, 1.0, 11, 0.01))
        dtx = encode(wide, dtx_pcm, lambda i: (2 if wide else 7) if i < 120 else (8 if wide else 4), dtx=True)
        write_storage(f'{prefix}-dtx.{ext}', wide, dtx)
        with open(f'{prefix}-dtx.ref', 'w') as f:
            f.write(reference_rms(wide, dtx))
        write_3gp(f'{prefix}-multi.3gp', wide, switch, 5)
        write_3gp(f'{prefix}-single.3gp', wide, switch, 1)
        write_3gp(f'{prefix}-lossy-multi.3gp', wide, lossy(switch, wide), 5)


if __name__ == '__main__':
    sys.exit(main())
