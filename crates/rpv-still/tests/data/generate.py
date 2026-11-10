#!/usr/bin/env python3
"""Writes the rpv-still fixtures and FFmpeg's decode of each into the given directory.

    nice -n 19 taskset -c 0-3 python3 generate.py OUTPUT_DIR

Every picture comes from a synthetic pattern (gradients, hard colour edges and seeded
noise). JPEGs are made by libjpeg-turbo's cjpeg/jpegtran (sampling, progression, restart
intervals, scan scripts), exiftool (orientation), ImageMagick (YCCK) and Pillow (Adobe CMYK);
PNGs by the small encoder below, which writes every colour type and bit depth, tRNS, Adam7,
all five row filters, split IDAT chunks and stored/fixed/dynamic DEFLATE blocks.

References:
  NAME.jpg.planes  JPEG: FFmpeg's decoded planes in the decoder's own `-pix_fmt`, unconverted.
  NAME.EXT.rgba    JPEG: libjpeg-turbo's RGBA (fancy upsampling), through ImageMagick.
                   PNG: FFmpeg `-pix_fmt rgba`, the bit-exact target (gray2-trns:
                   libpng, through ImageMagick, see LIBPNG).
  NAME.png.rgba64  16-bit PNG: FFmpeg `-pix_fmt rgba64be`, since FFmpeg dithers 16-bit samples
                   down to `rgba`; the test narrows it with rounding, as the decoder does.
Tools used for the committed files: FFmpeg 8.1.3; cjpeg/jpegtran from libjpeg-turbo 3.2.1;
ImageMagick 7.1.2-35 on Fedora's libjpeg-turbo 3.1.3; exiftool; Pillow 12.2.
"""
import io
import struct
import subprocess
import sys
import zlib
from pathlib import Path

FFMPEG = "/usr/bin/ffmpeg"
FFPROBE = "/usr/bin/ffprobe"
MAGICK = "/usr/bin/magick"


def pattern(width, height, seed=1):
    """RGB bytes: diagonal gradients, four hard-edged colour blocks and seeded noise."""
    state = seed
    out = bytearray()
    for y in range(height):
        for x in range(width):
            state = (state * 1103515245 + 12345) & 0x7FFFFFFF
            noise = (state >> 16) % 24 - 12
            r = x * 255 // max(width - 1, 1)
            g = y * 255 // max(height - 1, 1)
            b = (x + y) * 255 // max(width + height - 2, 1)
            if width // 4 < x < width // 2 and height // 4 < y < height // 2:
                r, g, b = 230, 20, 40
            elif x > 2 * width // 3 and y > 2 * height // 3:
                r, g, b = 20, 60, 220
            out += bytes(max(0, min(255, v + noise)) for v in (r, g, b))
    return bytes(out)


def ppm(width, height, rgb):
    return b"P6 %d %d 255\n" % (width, height) + rgb


def pgm(width, height, rgb):
    gray = bytes((rgb[i] * 77 + rgb[i + 1] * 150 + rgb[i + 2] * 29) >> 8
                 for i in range(0, len(rgb), 3))
    return b"P5 %d %d 255\n" % (width, height) + gray


def run(args, data=None):
    return subprocess.run(args, input=data, check=True, capture_output=True).stdout


def jpegs(out):
    w, h = 61, 43
    rgb = pattern(w, h)
    source, gray = ppm(w, h, rgb), pgm(w, h, rgb)
    cjpeg = lambda *a, src=source: run(["cjpeg", "-quality", "85", *a], src)
    made = {
        "baseline-444": cjpeg("-sample", "1x1"),
        "baseline-422": cjpeg("-sample", "2x1"),
        "baseline-420": cjpeg("-sample", "2x2"),
        "baseline-440": cjpeg("-sample", "1x2"),
        "baseline-411": cjpeg("-sample", "4x1"),
        "optimized-420": cjpeg("-sample", "2x2", "-optimize"),
        "quality100-444": run(["cjpeg", "-quality", "100", "-sample", "1x1"], source),
        "gray": cjpeg(src=gray),
        "progressive-420": cjpeg("-sample", "2x2", "-progressive"),
        "progressive-444": cjpeg("-sample", "1x1", "-progressive"),
        "progressive-gray": cjpeg("-progressive", src=gray),
        "restart-420": cjpeg("-sample", "2x2", "-restart", "2B"),
        "restart-progressive": cjpeg("-sample", "2x2", "-progressive", "-restart", "3B"),
        "rgb": cjpeg("-rgb", "-sample", "1x1"),
        "tiny-1x1": run(["cjpeg", "-sample", "2x2"], ppm(1, 1, pattern(1, 1))),
        "tiny-9x7": run(["cjpeg", "-sample", "2x2"], ppm(9, 7, pattern(9, 7, 7))),
    }
    # Sequential, one scan per component (non-interleaved), from a scan script.
    script = out / "sequential.scans"
    script.write_text("0;\n1;\n2;\n")
    made["sequential-scans"] = cjpeg("-sample", "2x2", "-scans", str(script))
    script.unlink()
    # FFmpeg's own MJPEG encoder, as some taggers write covers with it.
    made["ffmpeg-420"] = run([FFMPEG, "-v", "error", "-nostdin", "-threads", "1",
                              "-f", "ppm_pipe", "-i", "-", "-c:v", "mjpeg", "-q:v", "3",
                              "-pix_fmt", "yuvj420p", "-f", "image2pipe", "-"], source)
    for name, data in made.items():
        (out / f"{name}.jpg").write_bytes(data)
    for orientation in (3, 6, 8):
        name = out / f"exif-{orientation}.jpg"
        name.write_bytes(made["baseline-420"])
        run(["exiftool", "-q", "-overwrite_original", f"-Orientation#={orientation}",
             str(name)])
    # Adobe CMYK (Pillow writes inverted CMYK, transform 0) and YCCK (ImageMagick/libjpeg).
    from PIL import Image
    image = Image.frombytes("RGB", (w, h), rgb).convert("CMYK")
    buffer = io.BytesIO()
    image.save(buffer, "JPEG", quality=90)
    (out / "cmyk.jpg").write_bytes(buffer.getvalue())
    ycck = run(["magick", "ppm:-", "-colorspace", "CMYK", "-quality", "90", "jpeg:-"], source)
    (out / "ycck.jpg").write_bytes(ycck)


def chunk(kind, data):
    body = kind + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))


CHANNELS = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
ADAM7 = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2),
         (0, 1, 1, 2)]


def pack_row(samples, depth):
    if depth == 16:
        return b"".join(struct.pack(">H", s) for s in samples)
    if depth == 8:
        return bytes(samples)
    out, acc, bits = bytearray(), 0, 0
    for s in samples:
        acc = acc << depth | s
        bits += depth
        if bits == 8:
            out.append(acc)
            acc, bits = 0, 0
    if bits:
        out.append(acc << (8 - bits))
    return bytes(out)


def filter_row(kind, row, prev, bpp):
    out = bytearray()
    for i, x in enumerate(row):
        a = row[i - bpp] if i >= bpp else 0
        b = prev[i]
        c = prev[i - bpp] if i >= bpp else 0
        if kind == 1:
            p = a
        elif kind == 2:
            p = b
        elif kind == 3:
            p = (a + b) // 2
        elif kind == 4:
            pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
            p = a if pa <= pb and pa <= pc else (b if pb <= pc else c)
        else:
            p = 0
        out.append((x - p) & 255)
    return bytes([kind]) + bytes(out)


def png(width, height, color, depth, pixel, interlace=False, trns=None, palette=None,
        compress="dynamic", split=0, exif=None):
    """`pixel(x, y)` returns the sample tuple of one pixel."""
    bpp = max(1, CHANNELS[color] * depth // 8)
    passes = ADAM7 if interlace else [(0, 0, 1, 1)]
    raw = bytearray()
    row_index = 0
    for x0, y0, dx, dy in passes:
        xs = range(x0, width, dx)
        ys = range(y0, height, dy)
        if not xs or not ys:
            continue
        prev = bytes(len(pack_row([0] * CHANNELS[color] * len(xs), depth)))
        for y in ys:
            row = pack_row([s for x in xs for s in pixel(x, y)], depth)
            raw += filter_row(row_index % 5, row, prev, bpp)
            prev = row
            row_index += 1
    if compress == "stored":
        data = zlib.compress(bytes(raw), 0)
    elif compress == "fixed":
        z = zlib.compressobj(9, zlib.DEFLATED, 15, 9, zlib.Z_FIXED)
        data = z.compress(bytes(raw)) + z.flush()
    else:
        data = zlib.compress(bytes(raw), 9)
    header = struct.pack(">IIBBBBB", width, height, depth, color, 0, 0, int(interlace))
    body = chunk(b"IHDR", header)
    if exif is not None:
        body += chunk(b"eXIf", exif)
    if palette is not None:
        body += chunk(b"PLTE", b"".join(bytes(p) for p in palette))
    if trns is not None:
        body += chunk(b"tRNS", trns)
    if split:
        for i in range(0, len(data), split):
            body += chunk(b"IDAT", data[i:i + split])
    else:
        body += chunk(b"IDAT", data)
    return b"\x89PNG\r\n\x1a\n" + body + chunk(b"IEND", b"")


def pngs(out):
    w, h = 37, 29
    rgb = pattern(w, h, 3)

    def at(x, y):
        i = 3 * (y * w + x)
        return rgb[i:i + 3]

    def scaled(depth):
        top = (1 << depth) - 1
        return lambda x, y: tuple(v * top // 255 for v in at(x, y))

    def gray(depth):
        top = (1 << depth) - 1
        return lambda x, y: ((at(x, y)[0] * 2 + at(x, y)[1]) // 3 * top // 255,)

    def alpha(x, y, depth):
        top = (1 << depth) - 1
        return (x * 7 + y * 13) % 256 * top // 255

    palette = [((i * 37) % 256, (i * 91) % 256, (i * 53) % 256) for i in range(256)]
    made = {}
    for depth in (1, 2, 4, 8, 16):
        made[f"gray{depth}"] = png(w, h, 0, depth, gray(depth))
    for depth in (1, 2, 4, 8):
        top = (1 << depth) - 1
        made[f"palette{depth}"] = png(w, h, 3, depth, lambda x, y, t=top: ((x + 2 * y) % (t + 1),),
                                      palette=palette[:top + 1])
    for depth in (8, 16):
        made[f"rgb{depth}"] = png(w, h, 2, depth, scaled(depth))
        made[f"gray-alpha{depth}"] = png(w, h, 4, depth,
                                         lambda x, y, d=depth: gray(d)(x, y) + (alpha(x, y, d),))
        made[f"rgba{depth}"] = png(w, h, 6, depth,
                                   lambda x, y, d=depth: scaled(d)(x, y) + (alpha(x, y, d),))
    # Palette alpha shorter than the palette; transparency keys.
    made["palette8-trns"] = png(w, h, 3, 8, lambda x, y: ((x * 3 + y) % 200,),
                                palette=palette[:200], trns=bytes(range(0, 256, 2))[:100])
    made["palette4-short"] = png(w, h, 3, 4, lambda x, y: ((x + y) % 16,), palette=palette[:12])
    key8 = at(5, 5)
    made["rgb8-trns"] = png(w, h, 2, 8, lambda x, y: at(x, y) if (x + y) % 3 else key8,
                            trns=struct.pack(">HHH", *key8))
    made["gray8-trns"] = png(w, h, 0, 8, gray(8), trns=struct.pack(">H", gray(8)(3, 3)[0]))
    made["gray2-trns"] = png(w, h, 0, 2, gray(2), trns=struct.pack(">H", 1))
    made["rgb16-trns"] = png(w, h, 2, 16, lambda x, y: scaled(16)(x, y) if x % 4 else
                             (4660, 22136, 39612), trns=struct.pack(">HHH", 4660, 22136, 39612))
    # Adam7.
    made["gray1-interlaced"] = png(w, h, 0, 1, gray(1), interlace=True)
    made["palette4-interlaced"] = png(w, h, 3, 4, lambda x, y: ((x ^ y) % 16,),
                                      palette=palette[:16], interlace=True)
    made["rgb8-interlaced"] = png(w, h, 2, 8, scaled(8), interlace=True)
    made["rgba16-interlaced"] = png(w, h, 6, 16, lambda x, y: scaled(16)(x, y) + (alpha(x, y, 16),),
                                    interlace=True)
    made["tiny-interlaced-3x2"] = png(3, 2, 2, 8, lambda x, y: (x * 80, y * 200, 50),
                                      interlace=True)
    made["tiny-1x1"] = png(1, 1, 6, 8, lambda x, y: (10, 20, 30, 40))
    # DEFLATE block kinds and chunking.
    made["rgb8-stored"] = png(w, h, 2, 8, scaled(8), compress="stored")
    made["rgb8-fixed"] = png(w, h, 2, 8, scaled(8), compress="fixed")
    made["rgb8-split-idat"] = png(w, h, 2, 8, scaled(8), split=97)
    # eXIf orientation 6 (rotate 90 degrees clockwise to view).
    tiff = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0"
    made["rgb8-exif-6"] = png(w, h, 2, 8, scaled(8), exif=tiff)
    for name, data in made.items():
        (out / f"{name}.png").write_bytes(data)


# FFmpeg compares a grey tRNS key with the sample widened to 8 bits, so a key below 8 bits
# never matches; the PNG specification (and libpng) compares at the sample depth.
LIBPNG = {"gray2-trns"}


def references(out):
    for path in sorted(out.iterdir()):
        if path.suffix not in (".jpg", ".png"):
            continue
        base = [FFMPEG, "-v", "error", "-nostdin", "-threads", "1", "-noautorotate",
                "-i", str(path)]
        width, height, fmt = run([FFPROBE, "-v", "error", "-select_streams", "v:0",
                                  "-show_entries", "stream=width,height,pix_fmt", "-of",
                                  "csv=p=0", str(path)]).decode().strip().split(",")
        width, height = int(width), int(height)

        def magick():
            rgba = run([MAGICK, "-limit", "thread", "1", str(path), "-depth", "8", "rgba:-"])
            assert len(rgba) == width * height * 4, path
            return rgba

        if path.suffix == ".jpg":
            planes = run([*base, "-f", "rawvideo", "-pix_fmt", fmt, "-"])
            Path(f"{path}.planes").write_bytes(planes)
            (out / "formats.txt").open("a").write(f"{path.stem} {fmt}\n")
            # libjpeg-turbo's colour output (fancy upsampling), through ImageMagick.
            Path(f"{path}.rgba").write_bytes(magick())
        elif path.stem in LIBPNG:
            Path(f"{path}.rgba").write_bytes(magick())
        elif "16" in fmt or "48" in fmt or "64" in fmt:
            # FFmpeg dithers 16-bit samples down to `rgba`; keep its 16 bits instead.
            wide = run([*base, "-f", "rawvideo", "-pix_fmt", "rgba64be", "-"])
            Path(f"{path}.rgba64").write_bytes(wide)
        else:
            Path(f"{path}.rgba").write_bytes(run([*base, "-f", "rawvideo", "-pix_fmt",
                                                      "rgba", "-"]))


def main(out):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    (out / "formats.txt").write_text("")
    jpegs(out)
    pngs(out)
    references(out)


if __name__ == "__main__":
    main(sys.argv[1])
