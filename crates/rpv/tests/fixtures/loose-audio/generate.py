#!/usr/bin/env python3
"""Writes the loose audio fixtures (raw FLAC, MPEG audio, WAV, ADTS, AC-3/E-AC-3 and DTS) into
the given directory.

    nice -n 19 taskset -c 0-3 python3 generate.py OUTPUT_DIR

Every file comes from synthetic signals and the 32x32 four-quadrant PNG of the audio-only
fixtures, so a decoded cover can be checked pixel by pixel. A few files are rewritten after
encoding (variable FLAC blocking, an ID3v2 tag in front of FLAC, a VBRI header, WAV chunks).
"""
import base64
import struct
import subprocess
import sys
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "audio-only"))
from generate import flac_picture, png  # noqa: E402

FFMPEG = ["/usr/bin/ffmpeg", "-v", "error", "-nostdin", "-y", "-threads", "1",
          "-filter_threads", "1", "-bitexact"]
FLAC = ["flac", "-s", "-f", "--no-padding"]
LAME = ["lame", "--quiet", "--noreplaygain"]


def signal(rate, channels, duration, layout=None):
    """A chord per channel with a slow tremolo, so neighbouring frames differ."""
    terms = []
    for c in range(channels):
        f = 220 * (c + 2)
        terms.append(f"0.4*sin({f}*2*PI*t)*(0.6+0.4*sin(3*PI*t))+0.1*sin({f * 3 + 17}*2*PI*t)")
    layout = f":c={layout}" if layout else ""
    return ["-f", "lavfi", "-i",
            f"aevalsrc={'|'.join(terms)}:s={rate}:d={duration}{layout}"]


def ffmpeg(*args):
    subprocess.run([*FFMPEG, *args], check=True)


def raw(out, rate, channels, duration, fmt):
    ffmpeg(*signal(rate, channels, duration), "-f", fmt, str(out))


def flac_raw(out, src, rate, channels, bits, *options, sign="signed"):
    subprocess.run([*FLAC, "--force-raw-format", "--endian=little", f"--sign={sign}",
                    f"--channels={channels}", f"--bps={bits}", f"--sample-rate={rate}",
                    *options, "-o", str(out), str(src)], check=True)


def crc8(data):
    crc = 0
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = ((crc << 1) ^ 7) & 0xff if crc & 0x80 else (crc << 1) & 0xff
    return crc


def crc16(data):
    crc = 0
    for byte in data:
        crc ^= byte << 8
        for _ in range(8):
            crc = ((crc << 1) ^ 0x8005) & 0xffff if crc & 0x8000 else (crc << 1) & 0xffff
    return crc


def utf8_number(value):
    if value < 0x80:
        return bytes([value])
    for length in range(2, 8):
        if value < 1 << (5 * length + 1):
            break
    out = []
    for _ in range(length - 1):
        out.insert(0, 0x80 | (value & 0x3f))
        value >>= 6
    return bytes([(0xff << (8 - length)) & 0xff | value] + out)


def variable_blocking(path):
    """Rewrites a fixed-blocking FLAC file as variable blocking: each header gets the
    blocking bit and its first sample number instead of the frame number."""
    ana = path.with_suffix(".ana")
    subprocess.run(["flac", "-s", "-f", "-a", "-o", str(ana), str(path)], check=True)
    frames = []
    for line in ana.read_text().splitlines():
        if line.startswith("frame="):
            fields = dict(item.split("=") for item in line.split("\t"))
            frames.append((int(fields["offset"]), int(fields["blocksize"])))
    ana.unlink()
    data = path.read_bytes()
    out = bytearray(data[:frames[0][0]])
    sample = 0
    for index, (offset, block) in enumerate(frames):
        end = frames[index + 1][0] if index + 1 < len(frames) else len(data)
        frame = data[offset:end - 2]
        number_length = 1 if frame[4] < 0x80 else 8 - (~frame[4] & 0xff).bit_length()
        head = bytes([frame[0], frame[1] | 1, frame[2], frame[3]]) + utf8_number(sample)
        rest = frame[4 + number_length:]
        tail_len = {6: 1, 7: 2}.get(frame[2] >> 4, 0) + {12: 1, 13: 2, 14: 2}.get(frame[2] & 15, 0)
        header = head + rest[:tail_len]
        header += bytes([crc8(header)])
        body = header + rest[tail_len + 1:]
        out += body + struct.pack(">H", crc16(body))
        sample += block
    path.write_bytes(bytes(out))


def syncsafe(n):
    return bytes([(n >> 21) & 0x7f, (n >> 14) & 0x7f, (n >> 7) & 0x7f, n & 0x7f])


def id3v23_apic(picture):
    """An ID3v2.3 tag holding a title and a front-cover APIC frame."""
    def frame(kind, body):
        return kind + struct.pack(">I", len(body)) + b"\0\0" + body
    apic = b"\0image/png\0\x03cover\0" + picture
    body = frame(b"TIT2", b"\0loose") + frame(b"APIC", apic)
    return b"ID3\x03\0\0" + syncsafe(len(body)) + body


def mpeg_frames(data):
    """(offset, header) of every MPEG audio frame after an ID3v2 tag."""
    rates = {3: [44100, 48000, 32000], 2: [22050, 24000, 16000], 0: [11025, 12000, 8000]}
    l3 = {3: [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
          2: [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]}
    at = 0
    if data[:3] == b"ID3":
        at = 10 + sum(b << (7 * (3 - i)) for i, b in enumerate(data[6:10]))
    frames = []
    while at + 4 <= len(data):
        word = struct.unpack(">I", data[at:at + 4])[0]
        if word >> 21 != 0x7ff:
            break
        version = (word >> 19) & 3
        rate = rates[version][(word >> 10) & 3]
        bitrate = l3[3 if version == 3 else 2][(word >> 12) & 15] * 1000
        size = (144 if version == 3 else 72) * bitrate // rate + ((word >> 9) & 1)
        frames.append((at, word))
        at += size
    return frames


def vbri(path):
    """Replaces the Xing/LAME frame of a lame file by a Fraunhofer VBRI frame of the same
    size (version 1, frame count and byte count, an empty TOC)."""
    data = bytearray(path.read_bytes())
    frames = mpeg_frames(data)
    (first, word), (second, _) = frames[0], frames[1]
    audio = len(frames) - 1
    body = bytearray(second - first)
    body[:4] = struct.pack(">I", word)
    body[36:36 + 26] = (b"VBRI" + struct.pack(">HHHII", 1, 1105, 75, len(data) - first, audio)
                        + struct.pack(">HHHH", 0, 1, 2, 1))
    data[first:second] = body
    path.write_bytes(bytes(data))


def riff_append(path, chunk_id, body):
    data = bytearray(path.read_bytes())
    data += chunk_id + struct.pack("<I", len(body)) + body + (b"\0" if len(body) & 1 else b"")
    data[4:8] = struct.pack("<I", len(data) - 8)
    path.write_bytes(bytes(data))


def main(out):
    out = Path(out)
    work = out / "work"
    work.mkdir(parents=True, exist_ok=True)
    cover = work / "cover.png"
    cover.write_bytes(png())

    # FLAC: libFLAC 1.5.0 with and without seek tables, odd block sizes, 8/16/24 bit.
    pcm = work / "s16.raw"
    raw(pcm, 44100, 2, 1.0, "s16le")
    flac_raw(out / "flac-cover-seektable.flac", pcm, 44100, 2, 16, "-b", "1152", "-S", "0.25s",
             f"--picture=3||front|32x32x24|{cover}", "-T", "TITLE=loose")
    pcm = work / "s24.raw"
    raw(pcm, 48000, 2, 0.6, "s24le")
    flac_raw(out / "flac-24bit-noseektable.flac", pcm, 48000, 2, 24, "--no-seektable",
             "-b", "1000")
    pcm = work / "u8.raw"
    raw(pcm, 22050, 1, 0.5, "u8")
    flac_raw(out / "flac-8bit-block100.flac", pcm, 22050, 1, 8, "--lax", "-b", "100",
             sign="unsigned")
    variable = out / "flac-variable-blocking.flac"
    pcm = work / "s16-mono.raw"
    raw(pcm, 32000, 1, 1.0, "s16le")
    flac_raw(variable, pcm, 32000, 1, 16, "--no-seektable", "-b", "4608")
    variable_blocking(variable)
    ffmpeg(*signal(48000, 6, 0.15), "-c:a", "flac", out / "flac-51.flac")
    plain = work / "plain.flac"
    pcm = work / "s16-22k.raw"
    raw(pcm, 22050, 2, 0.6, "s16le")
    flac_raw(plain, pcm, 22050, 2, 16)
    (out / "flac-id3-apic.flac").write_bytes(id3v23_apic(cover.read_bytes()) + plain.read_bytes())
    comment = out / "flac-comment-picture.flac"
    comment.write_bytes(plain.read_bytes())
    block = base64.b64encode(flac_picture(cover.read_bytes())).decode()
    subprocess.run(["metaflac", f"--set-tag=METADATA_BLOCK_PICTURE={block}", str(comment)],
                   check=True)

    # MPEG audio: LAME VBR and CBR with and without the Xing/LAME tag, LSF, VBRI, Layer II.
    wav = work / "stereo44.wav"
    ffmpeg(*signal(44100, 2, 2.0), "-c:a", "pcm_s16le", wav)
    subprocess.run([*LAME, "-V", "4", "--ti", str(cover), "--tt", "loose", str(wav),
                    str(out / "mp3-vbr-lame-cover.mp3")], check=True)
    subprocess.run([*LAME, "-V", "5", "-t", str(wav), str(work / "vbr-notag.mp3")], check=True)
    vbri_file = out / "mp3-vbri.mp3"
    subprocess.run([*LAME, "-V", "5", str(wav), str(vbri_file)], check=True)
    vbri(vbri_file)
    wav = work / "mono48.wav"
    ffmpeg(*signal(48000, 1, 1.5), "-c:a", "pcm_s16le", wav)
    subprocess.run([*LAME, "-b", "128", str(wav), str(out / "mp3-cbr-info.mp3")], check=True)
    wav = work / "stereo32.wav"
    ffmpeg(*signal(32000, 2, 1.2), "-c:a", "pcm_s16le", wav)
    subprocess.run([*LAME, "-b", "96", "-t", "--id3v1-only", "--tt", "loose", str(wav),
                    str(out / "mp3-cbr-notag-id3v1.mp3")], check=True)
    wav = work / "mono22.wav"
    ffmpeg(*signal(22050, 1, 1.5), "-c:a", "pcm_s16le", wav)
    subprocess.run([*LAME, "-V", "6", str(wav), str(out / "mp3-lsf-vbr.mp3")], check=True)
    ffmpeg(*signal(48000, 2, 1.0), "-c:a", "mp2", "-b:a", "192k", out / "mp2-stereo.mp2")

    # WAV: plain, WAVE_FORMAT_EXTENSIBLE integer and float, RF64, MP3 inside, chunks.
    ffmpeg(*signal(44100, 2, 0.15), "-c:a", "pcm_s16le", "-metadata", "title=odd",
           out / "wav-s16-list.wav")
    ffmpeg(*signal(48000, 6, 0.05), "-c:a", "pcm_s24le", out / "wav-s24-51-extensible.wav")
    ffmpeg(*signal(44100, 3, 0.05, "3.0"), "-c:a", "pcm_f32le", out / "wav-f32-3ch-extensible.wav")
    ffmpeg(*signal(16000, 1, 0.2), "-c:a", "pcm_f64le", out / "wav-f64-mono.wav")
    ffmpeg(*signal(11025, 1, 0.3), "-c:a", "pcm_u8", out / "wav-u8-mono.wav")
    ffmpeg(*signal(22050, 2, 0.2), "-c:a", "pcm_s32le", out / "wav-s32-stereo.wav")
    ffmpeg(*signal(22050, 2, 0.2), "-c:a", "pcm_s16le", "-rf64", "always", out / "wav-rf64.wav")
    ffmpeg(*signal(44100, 2, 1.0), "-c:a", "libmp3lame", "-b:a", "128k", out / "wav-mp3.wav")
    tagged = out / "wav-id3-cover.wav"
    ffmpeg(*signal(22050, 1, 0.3), "-c:a", "pcm_s16le", tagged)
    riff_append(tagged, b"id3 ", id3v23_apic(cover.read_bytes()))
    cut = out / "wav-truncated.wav"
    ffmpeg(*signal(22050, 2, 0.3), "-c:a", "pcm_s16le", cut)
    cut.write_bytes(cut.read_bytes()[:-1001])
    unsized = out / "wav-unsized-data.wav"
    ffmpeg(*signal(22050, 1, 0.2), "-c:a", "pcm_s16le", unsized)
    data = bytearray(unsized.read_bytes())
    at = data.index(b"data")
    data[at + 4:at + 8] = b"\xff\xff\xff\xff"
    unsized.write_bytes(bytes(data))

    raw_elementary(out, cover)

    for path in work.iterdir():
        path.unlink()
    work.rmdir()


def raw_elementary(out, cover):
    """ADTS AAC, AC-3, E-AC-3 and DTS elementary streams from FFmpeg's own encoders."""
    adts = out / "adts-stereo-id3.aac"
    ffmpeg(*signal(44100, 2, 1.0), "-c:a", "aac", "-b:a", "128k", "-f", "adts", adts)
    adts.write_bytes(id3v23_apic(cover.read_bytes()) + adts.read_bytes())
    ffmpeg(*signal(22050, 1, 0.6), "-c:a", "aac", "-b:a", "48k", "-f", "adts",
           out / "adts-mono-22k.aac")
    ffmpeg(*signal(48000, 6, 0.5), "-c:a", "ac3", "-b:a", "384k", "-f", "ac3", out / "ac3-51.ac3")
    ffmpeg(*signal(44100, 2, 0.5), "-c:a", "ac3", "-b:a", "160k", "-f", "ac3",
           out / "ac3-stereo-44k.ac3")
    ffmpeg(*signal(48000, 2, 0.5), "-c:a", "eac3", "-b:a", "192k", "-f", "eac3",
           out / "eac3-stereo.eac3")
    ffmpeg(*signal(48000, 6, 0.5), "-strict", "-2", "-c:a", "dca", "-b:a", "768k", "-f", "dts",
           out / "dts-51.dts")


if __name__ == "__main__":
    main(sys.argv[1])
