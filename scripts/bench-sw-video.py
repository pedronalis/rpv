#!/usr/bin/env python3
"""Decode-speed bench of every own software video decoder at 1080p and 4K.

Two steps, both CPU-only and conservative (nice 19, 4 CPUs):

  encode   cut 30 s clips per codec/resolution from one 4K source with
           /usr/bin/ffmpeg (under nice 19 + taskset 0-3) into target/bench-sw/clips.
  measure  run the ignored player test `hevc_cpu_decode_speed_of_a_real_file`
           (the CPU facade, native backend and FFmpeg bridge on the same
           packets) for each clip through the CPU guard, with the load
           recorded around each run. Results go to target/bench-sw/results.jsonl.

usage: bench-sw-video.py encode SOURCE_4K_CLIP [name ...]
       bench-sw-video.py measure [name ...]
"""
import json, os, re, subprocess, sys, time
from pathlib import Path

root = Path(__file__).resolve().parents[1]
out = root / "target/bench-sw"
clips = out / "clips"
guard = "/home/pedro/dev/active/rpv/scripts/cpu-proof-guard.py"
FFMPEG = "/usr/bin/ffmpeg"

# name -> (container, 1080p args, 4K args, pixel format)
V = "-an -sn"
SPECS = {
    "mpeg1": ("mpg", "-c:v mpeg1video -b:v 8M -maxrate 8M -bufsize 2M", None, "yuv420p"),
    "mpeg2": ("mpg", "-c:v mpeg2video -b:v 15M -maxrate 15M -bufsize 8M -threads 4",
              "-c:v mpeg2video -b:v 40M -maxrate 40M -bufsize 20M -threads 4", "yuv420p"),
    "mpeg4asp": ("mkv", "-c:v libxvid -b:v 5M -threads 4", "-c:v libxvid -b:v 15M -threads 4", "yuv420p"),
    "vp8": ("webm", "-c:v libvpx -b:v 6M -crf 10 -cpu-used 4 -threads 4",
            "-c:v libvpx -b:v 15M -crf 10 -cpu-used 4 -threads 4", "yuv420p"),
    "vp9": ("webm", "-c:v libvpx-vp9 -b:v 5M -cpu-used 5 -row-mt 1 -tile-columns 2 -threads 4",
            "-c:v libvpx-vp9 -b:v 15M -cpu-used 5 -row-mt 1 -tile-columns 3 -threads 4", "yuv420p"),
    "theora": ("ogv", "-c:v libtheora -q:v 7", "-c:v libtheora -q:v 7", "yuv420p"),
    "prores": ("mov", "-c:v prores_ks -profile:v 2 -threads 4", "-c:v prores_ks -profile:v 2 -threads 4", "yuv422p10le"),
    "dnxhd": ("mov", "-c:v dnxhd -profile:v dnxhr_hq -threads 4", "-c:v dnxhd -profile:v dnxhr_hq -threads 4", "yuv422p"),
    "h264": ("mkv", "-c:v libx264 -preset medium -b:v 8M -threads 4",
             "-c:v libx264 -preset medium -b:v 25M -threads 4", "yuv420p"),
    "hevc": ("mkv", "-c:v libx265 -preset fast -b:v 5M -x265-params pools=4:frame-threads=2:log-level=error",
             "-c:v libx265 -preset fast -b:v 15M -x265-params pools=4:frame-threads=2:log-level=error", "yuv420p10le"),
    "av1": ("mkv", "-c:v libsvtav1 -preset 8 -b:v 4M -svtav1-params lp=4",
            "-c:v libsvtav1 -preset 8 -b:v 12M -svtav1-params lp=4", "yuv420p"),
}
SIZES = {"1080p": (1920, 1080), "4k": (3840, 2160)}
# FFmpeg has no VC-1 encoder. Clip made by hand from the public FATE sample
# target/fate/vc1/SA20021.vc1 (Advanced profile, progressive, 704x480, 60
# frames): remuxed with `-f vc1 -r 25 -c copy` into Matroska and looped 12x
# with `-stream_loop 11 -c copy` to 720 frames. SD only; no 1080p/4K stream exists.


def clip_path(name, size):
    return clips / f"{name}-{size}.{SPECS[name][0]}"


def encode(source, names):
    clips.mkdir(parents=True, exist_ok=True)
    for name in names:
        container, a1080, a4k, pix = SPECS[name]
        for size, (w, h) in SIZES.items():
            args = a1080 if size == "1080p" else a4k
            dst = clip_path(name, size)
            if args is None or dst.exists():
                continue
            cmd = ["nice", "-n", "19", "taskset", "-c", "0-3", FFMPEG, "-hide_banner", "-loglevel", "error", "-y",
                   "-i", source, "-vf", f"scale={w}:{h}:flags=bicubic,format={pix}", *V.split(), *args.split(),
                   str(dst) + ".part." + container]
            t = time.time()
            subprocess.run(cmd, check=True)
            os.rename(str(dst) + ".part." + container, dst)
            print(f"encoded {dst.name} {dst.stat().st_size/1e6:.1f} MB in {time.time()-t:.0f}s", flush=True)


def heavy_units():
    r = subprocess.run(["systemctl", "--user", "list-units", "--state=running", "--no-legend", "--plain", "rpv-*"],
                       capture_output=True, text=True)
    return sorted(l.split()[0] for l in r.stdout.splitlines() if "cpu-heavy" in l or "phase7" in l or "wait" in l)


def probe(path):
    r = subprocess.run(["/usr/bin/ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                        "stream=width,height,avg_frame_rate,r_frame_rate", "-of", "json", str(path)],
                       capture_output=True, text=True, check=True)
    s = json.loads(r.stdout)["streams"][0]
    rate = s["avg_frame_rate"] if s["avg_frame_rate"] != "0/0" else s["r_frame_rate"]
    num, den = map(int, rate.split("/"))
    return s["width"], s["height"], num / den if den and num else 24000 / 1001


def measure_one(label, path, seconds):
    env = dict(os.environ, RPV_HEVC_PERF_FILE=str(path), RPV_HEVC_PERF_SECONDS=str(seconds))
    cmd = ["python3", guard, "--heavy", "--", "cargo", "test", "-p", "rpv", "--release", "--lib",
           "hevc_cpu_decode_speed_of_a_real_file", "--", "--ignored", "--nocapture"]
    for attempt in range(60):
        load0 = os.getloadavg()[0]
        units0 = heavy_units()
        t = time.time()
        r = subprocess.run(cmd, cwd=root, env=env, capture_output=True, text=True)
        load1 = os.getloadavg()[0]
        text = r.stdout + r.stderr
        # quiet-run keeps only a tail on screen; the full output is in its log.
        full = re.search(r"completa em (\S+\.log)", text)
        if full and Path(full[1]).exists():
            text = Path(full[1]).read_text()
        if r.returncode == 75:
            print(f"{label}: guard yielded (75), retry in 60 s", flush=True)
            time.sleep(60)
            continue
        break
    rec = {"label": label, "file": str(path), "exit": r.returncode, "wall_s": round(time.time() - t, 1),
           "load_start": round(load0, 2), "load_end": round(load1, 2), "units_start": units0,
           "units_end": heavy_units()}
    for backend in ("native", "ffmpeg"):
        m = re.search(rf"{backend}: (\d+)x(\d+) (\S+) (\d+) packets, (\d+) frames in ([\d.]+)s = ([\d.]+) fps", text)
        if m:
            rec[backend] = {"frames": int(m[5]), "seconds": float(m[6]), "fps": float(m[7])}
    if r.returncode:
        rec["tail"] = text[-1500:]
    return rec


def measure(names):
    jobs = []
    for name in names:
        if name == "vc1":
            jobs.append(("vc1-704x480", clips / "vc1-704x480.mkv"))
            continue
        for size in SIZES:
            if clip_path(name, size).exists():
                jobs.append((f"{name}-{size}", clip_path(name, size)))
    with open(out / "results.jsonl", "a") as f:
        for label, path in jobs:
            rec = measure_one(label, path, 30)
            if Path(path).exists():
                w, h, fps = probe(path)
                rec.update(width=w, height=h, source_fps=round(fps, 3))
            f.write(json.dumps(rec) + "\n")
            f.flush()
            print(json.dumps({k: v for k, v in rec.items() if k != "tail"}), flush=True)


if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "encode":
        encode(sys.argv[2], sys.argv[3:] or list(SPECS))
    elif cmd == "measure":
        measure(sys.argv[2:] or list(SPECS) + ["vc1"])
    else:
        sys.exit(__doc__)
