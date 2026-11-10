"""Regenerates the Speex fixtures: synthetic speech encoded by libspeex through FFmpeg.

The signal is a source-filter synthesiser (a glottal pulse train with a gliding pitch
through formant resonators, syllable envelopes and broadband fricative bursts), so the
pitch predictor, the LSP quantiser and the high bands all see speech-like material. Some
fixtures put pauses with faint background noise between phrases, so VBR and DTX switch to
their silence modes.

Outputs (Ogg Speex unless stated, 2 s each):
  nb-q<N>.spx        8 kHz CBR at qualities 0, 1, 2, 3, 5, 7, 9, 10: narrowband sub-modes
                     1 (vocoder), 8, 2, 3, 4, 5, 6 and 7
  wb-q<N>.spx        16 kHz CBR at qualities 0, 2, 4, 6, 8, 10: every wideband sub-mode
  uwb-q<N>.spx       32 kHz CBR at qualities 0, 3 and 8
  nb-vbr.spx, wb-vbr.spx, uwb-vbr.spx   VBR (with its voice activity detection), 3 s
  nb-dtx.spx, wb-dtx.spx, uwb-dtx.spx   CBR with VAD and DTX, 3 s: null-mode frames
  nb-stereo.spx, wb-stereo.spx, uwb-stereo.spx   intensity stereo (in-band parameters)
  nb-fpp4.spx, wb-fpp3.spx              four and three frames per Ogg packet
  nb-stereo-fpp2.spx  stereo with two frames per packet (FFmpeg overwrites the first
                     frame's second half here; libspeex is the reference)
  wb.flv             wb-q8.spx's packets in FLV (no header: the rate selects the mode)
  nb-stereo.mkv      nb-stereo.spx's packets in Matroska (A_MS/ACM, tag 0xA109)
  nb.avi             nb-q0.spx's packets in AVI (tag 0xA109; FFmpeg's muxer adds empty
                     chunks to keep the audio clock)

Run `python3 -I generate.py` here; `sha256sum --check SHA256SUMS` pins the committed bytes.
"""

import math
import os
import struct
import subprocess
import wave

FFMPEG = os.environ.get('RPV_FFMPEG', '/usr/bin/ffmpeg')


class Lcg:
    def __init__(self, seed):
        self.state = seed & 0xFFFFFFFF

    def uniform(self):
        self.state = (self.state * 1664525 + 1013904223) & 0xFFFFFFFF
        return self.state / 2147483648.0 - 1.0


FORMANTS = [(730, 1090, 2440, 3400, 4300), (270, 2290, 3010, 3600, 4500),
            (300, 870, 2240, 3300, 4400), (530, 1840, 2480, 3500, 4600),
            (570, 840, 2410, 3350, 4250)]


def speech(rate, seconds, seed, pauses=False):
    noise = Lcg(seed)
    formants = 3 if rate == 8000 else 5
    state = [[0.0, 0.0] for _ in range(formants)]
    out, phase = [], 0.0
    for n in range(int(rate * seconds)):
        t = n / rate
        f0 = 110 + 40 * math.sin(2 * math.pi * 0.6 * t + seed) + 12 * math.sin(2 * math.pi * 2.9 * t)
        phase = (phase + f0 / rate) % 1.0
        if phase < 0.4:
            source = 0.5 * (1 - math.cos(math.pi * phase / 0.4))
        elif phase < 0.6:
            source = math.cos(0.5 * math.pi * (phase - 0.4) / 0.2)
        else:
            source = 0.0
        source += 0.02 * noise.uniform() - 0.35
        syllable = (t * 4.0) % 1.0
        envelope = math.sin(math.pi * min(syllable / 0.8, 1.0)) ** 0.5 if syllable < 0.8 else 0.0
        vowel = FORMANTS[int(t * 4.0 + seed) % len(FORMANTS)]
        x = source * envelope
        for k in range(formants):
            r = math.exp(-math.pi * (60 + 40 * k) / rate)
            a1, a2 = 2 * r * math.cos(2 * math.pi * vowel[k] / rate), -r * r
            y = (1 - r) * x + a1 * state[k][0] + a2 * state[k][1]
            state[k][1], state[k][0] = state[k][0], y
        sample = sum(s[0] * 0.9 ** k for k, s in enumerate(state))
        if 0.8 <= syllable < 0.95:
            sample += 0.1 * noise.uniform() * math.sin(math.pi * (syllable - 0.8) / 0.15)
        if pauses and (t % 1.5) > 1.0:
            sample = 0.002 * noise.uniform()
        out.append(0.9 * sample)
    return out


def write_wav(path, rate, channels):
    with wave.open(path, 'wb') as w:
        w.setnchannels(len(channels))
        w.setsampwidth(2)
        w.setframerate(rate)
        frames = bytearray()
        for samples in zip(*channels):
            for s in samples:
                frames += struct.pack('<h', max(-32768, min(32767, round(s * 32767))))
        w.writeframes(bytes(frames))


def ffmpeg(*args):
    subprocess.run([FFMPEG, '-nostdin', '-v', 'error', '-y', *args], check=True)


def encode(name, rate, seconds=2.0, seed=1, stereo=False, pauses=False, options=()):
    left = speech(rate, seconds, seed, pauses)
    channels = [left]
    if stereo:
        other = speech(rate, seconds, seed + 7, pauses)
        channels = [[a + 0.3 * b for a, b in zip(left, other)],
                    [0.4 * a + b for a, b in zip(left, other)]]
        channels = [[0.7 * s for s in c] for c in channels]
    wav = name + '.wav'
    write_wav(wav, rate, channels)
    ffmpeg('-i', wav, '-c:a', 'libspeex', *options, '-fflags', '+bitexact', '-flags', '+bitexact',
           '-f', 'ogg', name)
    os.remove(wav)


def main():
    for q in [0, 1, 2, 3, 5, 7, 9, 10]:
        encode(f'nb-q{q}.spx', 8000, seed=q, options=['-cbr_quality', str(q)])
    for q in [0, 2, 4, 6, 8, 10]:
        encode(f'wb-q{q}.spx', 16000, seed=q + 20, options=['-cbr_quality', str(q)])
    for q in [0, 3, 8]:
        encode(f'uwb-q{q}.spx', 32000, seed=q + 40, options=['-cbr_quality', str(q)])
    for band, rate, q in [('nb', 8000, 4), ('wb', 16000, 8), ('uwb', 32000, 6)]:
        encode(f'{band}-vbr.spx', rate, 3.0, seed=50, pauses=True, options=['-q:a', str(q)])
        encode(f'{band}-stereo.spx', rate, seed=60, stereo=True, options=['-cbr_quality', str(q)])
    for band, rate in [('nb', 8000), ('wb', 16000), ('uwb', 32000)]:
        encode(f'{band}-dtx.spx', rate, 3.0, seed=70, pauses=True,
               options=['-cbr_quality', '5', '-vad', '1', '-dtx', '1'])
    encode('nb-fpp4.spx', 8000, seed=80, options=['-cbr_quality', '6', '-frames_per_packet', '4'])
    encode('wb-fpp3.spx', 16000, seed=81, options=['-cbr_quality', '7', '-frames_per_packet', '3'])
    encode('nb-stereo-fpp2.spx', 8000, seed=82, stereo=True,
           options=['-cbr_quality', '5', '-frames_per_packet', '2'])
    flags = ['-fflags', '+bitexact', '-flags', '+bitexact']
    ffmpeg('-i', 'wb-q8.spx', '-c', 'copy', *flags, '-f', 'flv', 'wb.flv')
    ffmpeg('-i', 'nb-q0.spx', '-c', 'copy', *flags, '-f', 'avi', 'nb.avi')
    ffmpeg('-i', 'nb-stereo.spx', '-c', 'copy', *flags, '-f', 'matroska', 'nb-stereo.mkv')
    names = sorted(n for n in os.listdir('.') if n.endswith(('.spx', '.flv', '.mkv', '.avi')))
    with open('SHA256SUMS', 'w') as sums:
        for n in names:
            digest = subprocess.run(['sha256sum', n], capture_output=True, text=True, check=True)
            sums.write(digest.stdout)


if __name__ == '__main__':
    os.chdir(os.path.dirname(os.path.abspath(__file__)))
    main()
