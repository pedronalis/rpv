#!/usr/bin/env python3
"""Synthetic training pairs for the learned CamFlow per-pixel decision.

Each sample renders eight pictures of fixed credits/titles, rolling credits,
fading or popping text and outlined shapes animated on 2s/3s over a real
background panned with a sub-pixel camera, sends them through an x264 or
MPEG-2 round trip with the ffmpeg CLI and keeps four consecutive pictures from
the middle. Labels come from the clean render and describe, per pixel of
frame t, the motion t -> t+1:

    0 follows the camera, 1 fixed on screen, 2 own motion, 255 ignore.

Only numpy, PIL and the ffmpeg/fontconfig CLIs are used (no torch).
"""
from __future__ import annotations

import argparse
import ast
import functools
import hashlib
import json
import math
import multiprocessing as mp
import os
import subprocess
import sys
import tempfile
import time
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

HERE = Path(__file__).resolve().parent

LABEL_CAMERA, LABEL_FIXED, LABEL_OWN, LABEL_IGNORE = 0, 1, 2, 255

RENDER_FRAMES = 8
KEPT = 4
# Coverage band treated as a layer edge (ignored). Tighter than (0.05, 0.95) so
# a labelled pixel carries at most ~1.3 levels of another layer's motion.
COV_LO, COV_HI = 0.005, 0.995
# Layer-content difference thresholds (premultiplied, 0..1) used to decide
# whether a pixel of an animated layer kept its content under a hypothesis.
SAME_THR = 1.0 / 255.0
OWN_THR = 8.0 / 255.0
FLAT_STD = 1.0
CAM_MIN, CAM_MAX = 0.5, 16.0
QUANT = 256.0  # camera/roll steps are multiples of 1/256 px (exact cumsums)

KINDS = [
    ("static_text", 0.35),
    ("rolling_text", 0.15),
    ("fading_text", 0.15),
    ("outlines", 0.25),
    ("text_outlines", 0.10),
]
SPLITS = {"train": 0, "val": 1}
MPEG2_SIZE = (720, 480)
FPS = "24000/1001"


# --------------------------------------------------------------------------
# Sources


def load_sources() -> tuple[list[tuple[str, list[float]]], str]:
    """SOURCES from dataset.py: imported when torch is present, else parsed."""
    sys.path.insert(0, str(HERE))
    try:
        import dataset  # type: ignore

        return [(p, list(t)) for p, t in dataset.SOURCES], "import"
    except ImportError:
        tree = ast.parse((HERE / "dataset.py").read_text())
        for node in tree.body:
            if isinstance(node, ast.Assign) and any(
                getattr(t, "id", "") == "SOURCES" for t in node.targets
            ):
                return [(p, list(t)) for p, t in ast.literal_eval(node.value)], "ast"
    raise RuntimeError("SOURCES not found in dataset.py")


class SourcePool:
    """Background pictures decoded at native size from the training clips."""

    OFFSETS = (0.0, 5.0, 10.0, 15.0, 20.0, 25.0)
    MIN_LUMA_STD = 12.0

    def __init__(self, cache_dir: Path):
        self.cache_dir = Path(cache_dir)
        sources, self.how = load_sources()
        self.entries: list[tuple[str, float]] = []
        for path, times in sources:
            if not Path(path).is_file():
                continue
            for ts in times:
                for off in self.OFFSETS:
                    self.entries.append((path, float(ts) + off))
        if not self.entries:
            raise RuntimeError("no SOURCES file is present on disk")

    def _cache_path(self, i: int) -> Path:
        path, t = self.entries[i]
        h = hashlib.sha1(path.encode()).hexdigest()[:10]
        return self.cache_dir / f"{h}_{t:09.3f}.png"

    def load(self, i: int) -> Image.Image:
        cp = self._cache_path(i)
        if not cp.is_file():
            path, t = self.entries[i]
            self.cache_dir.mkdir(parents=True, exist_ok=True)
            tmp = cp.with_suffix(f".{os.getpid()}.tmp.png")
            cmd = [
                "ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-threads", "2",
                "-ss", f"{t:.3f}", "-i", path, "-frames:v", "1",
                "-pix_fmt", "rgb24", str(tmp),
            ]
            subprocess.run(cmd, check=True)
            os.replace(tmp, cp)
        return Image.open(cp).convert("RGB")

    def __call__(self, rng: np.random.Generator) -> tuple[Image.Image, dict]:
        for _ in range(64):
            i = int(rng.integers(len(self.entries)))
            img = self.load(i)
            luma = np.asarray(img.convert("L"), dtype=np.float32)
            if luma.std() >= self.MIN_LUMA_STD:
                path, t = self.entries[i]
                return img, {"path": path, "time": t}
        raise RuntimeError("no textured background found")


def synthetic_background(width: int, height: int) -> Callable:
    """Smooth textured background for tests (no decoding)."""

    def provider(rng: np.random.Generator) -> tuple[Image.Image, dict]:
        yy, xx = np.mgrid[0:height, 0:width].astype(np.float32)
        img = np.zeros((height, width, 3), np.float32)
        for c in range(3):
            acc = np.full((height, width), 0.45, np.float32)
            for _ in range(6):
                fx, fy = rng.uniform(0.01, 0.09, 2)
                ph = rng.uniform(0, 2 * np.pi)
                acc += rng.uniform(0.04, 0.12) * np.sin(fx * xx + fy * yy + ph)
            img[..., c] = acc
        out = Image.fromarray((np.clip(img, 0, 1) * 255 + 0.5).astype(np.uint8))
        return out, {"path": "synthetic", "time": 0.0}

    return provider


# --------------------------------------------------------------------------
# Fonts


@dataclass(frozen=True)
class FontEntry:
    family: str
    style: str
    file: str
    index: int
    cjk: bool


LATIN_PATTERNS = [
    "Liberation Sans:style=Regular", "Liberation Sans:style=Bold",
    "Liberation Serif:style=Regular", "Liberation Serif:style=Bold",
    "Noto Sans:style=Regular", "Noto Sans:style=Bold",
    "Noto Serif:style=Regular", "Noto Serif:style=Bold",
    "Open Sans:style=Regular", "Lato:style=Regular", "Lato:style=Bold",
    "Montserrat:style=Regular", "Oswald:style=Regular", "Anton:style=Regular",
    "Arial:style=Regular", "Arial:style=Bold", "Georgia:style=Regular",
    "Impact:style=Regular", "Comic Sans MS:style=Regular",
    "Nimbus Roman:style=Regular", "Nimbus Sans:style=Bold",
    "Cantarell:style=Regular", "Inter:style=Regular", "Literata:style=Regular",
    "Courier Prime:style=Regular", "Atkinson Hyperlegible:style=Regular",
    "DejaVu Sans:style=Bold", "Comfortaa:style=Regular",
]
CJK_PATTERNS = [
    "Noto Sans CJK JP:style=Regular", "Noto Sans CJK JP:style=Bold",
    "Noto Serif CJK JP:style=Regular", "Noto Serif CJK JP:style=Bold",
]


def _fc_match(pattern: str) -> tuple[str, str, int] | None:
    try:
        out = subprocess.run(
            ["fc-match", "-f", "%{family}\t%{file}\t%{index}", pattern],
            capture_output=True, text=True, timeout=20,
        ).stdout
    except (OSError, subprocess.TimeoutExpired):
        return None
    parts = out.strip().split("\t")
    if len(parts) != 3 or not parts[1]:
        return None
    return parts[0], parts[1], int(parts[2] or 0)


def _font_renders(entry: FontEntry, probe: str) -> bool:
    try:
        f = ImageFont.truetype(entry.file, 32, index=entry.index)
        box = f.getbbox(probe)
        if box[2] - box[0] < 8:
            return False
        img = Image.new("L", (box[2] + 4, box[3] + 4))
        ImageDraw.Draw(img).text((2, 2), probe, font=f, fill=255)
        return np.asarray(img).max() > 128
    except OSError:
        return False


@functools.lru_cache(maxsize=1)
def discover_fonts() -> tuple[FontEntry, ...]:
    """Fonts that fontconfig really resolves to the asked family."""
    found: list[FontEntry] = []
    seen: set[tuple[str, int]] = set()
    for pats, cjk, probe in ((LATIN_PATTERNS, False, "Ação Wy"), (CJK_PATTERNS, True, "監督 原画")):
        for pat in pats:
            fam, style = pat.split(":style=")
            m = _fc_match(pat)
            if m is None or fam.lower() not in m[0].lower():
                continue
            key = (m[1], m[2])
            if key in seen:
                continue
            e = FontEntry(fam, style, m[1], m[2], cjk)
            if _font_renders(e, probe):
                seen.add(key)
                found.append(e)
    if not any(not f.cjk for f in found):
        raise RuntimeError("no Latin font resolved through fc-match")
    return tuple(found)


@functools.lru_cache(maxsize=512)
def get_font(entry: FontEntry, size: int) -> ImageFont.FreeTypeFont:
    return ImageFont.truetype(entry.file, size, index=entry.index)


# --------------------------------------------------------------------------
# Text content

ROLES_EN = ["Director", "Original Story", "Screenplay", "Character Design",
            "Animation Director", "Art Director", "Color Design",
            "Director of Photography", "Editing", "Sound Director", "Music",
            "Producer", "Key Animation", "In-Between Animation", "Background Art",
            "Theme Song", "Production", "Translation", "Subtitles", "Storyboard"]
ROLES_PT = ["Direção", "História Original", "Roteiro", "Design de Personagens",
            "Direção de Animação", "Direção de Arte", "Música", "Produção",
            "Animação-Chave", "Cenários", "Edição", "Tradução", "Legendas",
            "Elenco de Dublagem", "Fotografia", "Revisão"]
ROLES_JA = ["監督", "原作", "脚本", "キャラクターデザイン", "作画監督", "美術監督",
            "色彩設計", "撮影監督", "編集", "音響監督", "音楽", "プロデューサー",
            "原画", "動画", "背景", "主題歌", "制作", "絵コンテ"]
JA_SURN = ["山田", "佐藤", "鈴木", "高橋", "田中", "渡辺", "伊藤", "中村", "小林",
           "加藤", "吉田", "山本", "松本", "井上", "木村", "林", "清水", "森", "池田"]
JA_GIVEN = ["太郎", "花子", "健", "美咲", "翔太", "陽菜", "大輔", "由美", "誠", "愛",
            "拓也", "さくら", "直樹", "真理子", "剛", "優子"]
SYL = ["ka", "ki", "ku", "ta", "shi", "to", "na", "mi", "ro", "yu", "sa", "ha",
       "ri", "no", "mo", "ke", "se", "a", "o", "ji", "ra", "yo", "ma", "e", "chi"]
TITLES = ["EPISODE 5", "Episódio 12", "Fim", "To Be Continued", "Next Episode",
          "Próximo Episódio", "THE END", "Prologue", "Capítulo 3: O Retorno",
          "Opening Theme", "Ending Theme", "Part II", "Uma Semana Depois",
          "Seven Years Later", "Flashback", "Interlude", "Final Chapter"]
TITLES_JA = ["第五話", "最終回", "次回予告", "おわり", "第三章 帰還", "一年後",
             "プロローグ", "エンディング"]
SUBS = ["Eu não vou desistir agora.", "Where are you going?",
        "Você ouviu isso também?", "We have to leave before dawn.",
        "Espera, ainda não terminou!", "That is not what I meant.",
        "Obrigado por tudo até aqui.", "Did you see the lights last night?"]


def latin_name(rng) -> str:
    def word():
        return "".join(rng.choice(SYL) for _ in range(int(rng.integers(2, 4)))).capitalize()
    return f"{word()} {word()}"


def ja_name(rng) -> str:
    return f"{rng.choice(JA_SURN)} {rng.choice(JA_GIVEN)}"


# --------------------------------------------------------------------------
# Rendering helpers


def q(v: float) -> float:
    """Quantize to 1/256 px so cumulative offsets are exact in binary float."""
    return round(v * QUANT) / QUANT


def place(local: np.ndarray, pos: tuple[float, float], H: int, W: int) -> np.ndarray:
    """Put a premultiplied RGBA local canvas at a sub-pixel screen position."""
    x, y = pos
    ix, iy = math.floor(x), math.floor(y)
    fx, fy = x - ix, y - iy
    if fx or fy:
        pad = 3
        h, w, _ = local.shape
        src = np.zeros((h + 2 * pad, w + 2 * pad, 4), np.float32)
        src[pad:-pad, pad:-pad] = local
        res = np.empty_like(src)
        for c in range(4):
            im = Image.fromarray(np.ascontiguousarray(src[..., c]))
            res[..., c] = np.asarray(im.transform(
                im.size, Image.Transform.AFFINE, (1, 0, -fx, 0, 1, -fy),
                resample=Image.Resampling.BICUBIC))
        a = np.clip(res[..., 3], 0.0, 1.0)
        res[..., :3] = np.clip(res[..., :3], 0.0, a[..., None])
        res[..., 3] = a
        arr, ox, oy = res, ix - pad, iy - pad
    else:
        arr, ox, oy = local, ix, iy
    full = np.zeros((H, W, 4), np.float32)
    h, w, _ = arr.shape
    x0, y0 = max(ox, 0), max(oy, 0)
    x1, y1 = min(ox + w, W), min(oy + h, H)
    if x1 > x0 and y1 > y0:
        full[y0:y1, x0:x1] = arr[y0 - oy:y1 - oy, x0 - ox:x1 - ox]
    return full


def box3(a: np.ndarray) -> np.ndarray:
    p = np.pad(a, 1, mode="edge")
    H, W = a.shape
    s = np.zeros_like(a)
    for dy in range(3):
        for dx in range(3):
            s += p[dy:dy + H, dx:dx + W]
    return s / 9.0


def luma_std3(img: np.ndarray) -> np.ndarray:
    y = (0.299 * img[..., 0] + 0.587 * img[..., 1] + 0.114 * img[..., 2]).astype(np.float32)
    m = box3(y)
    return np.sqrt(np.maximum(box3(y * y) - m * m, 0.0))


def maxabs(a: np.ndarray, b: np.ndarray) -> np.ndarray:
    return np.abs(a - b).max(axis=-1)


# --------------------------------------------------------------------------
# Layers


@dataclass
class Layer:
    kind: str                 # meta kind
    motion: str               # fixed | camera | own | pose
    locals_: list             # local premultiplied canvases (one per pose)
    pose_of: list             # pose index per render frame
    pos: list                 # (x, y) top-left per render frame
    opacity: list             # per render frame
    meta: dict = field(default_factory=dict)

    def local(self, i: int) -> np.ndarray:
        return self.locals_[self.pose_of[i]]

    def render(self, i: int, H: int, W: int, offset=(0.0, 0.0)) -> np.ndarray:
        x, y = self.pos[i]
        return place(self.local(i), (x + offset[0], y + offset[1]), H, W)


def pick_fill(rng) -> tuple[int, int, int]:
    r = rng.random()
    if r < 0.5:
        v = int(rng.integers(225, 256))
        return (v, v, v)
    if r < 0.72:
        return (255, int(rng.integers(205, 245)), int(rng.integers(40, 130)))
    h = rng.random()
    s = rng.uniform(0.5, 1.0)
    rgb = np.array([abs(h * 6 - 3) - 1, 2 - abs(h * 6 - 2), 2 - abs(h * 6 - 4)])
    rgb = np.clip(rgb, 0, 1)
    rgb = (1 - s) + s * rgb
    return tuple(int(c) for c in (rgb * rng.uniform(180, 255)).astype(int))


def render_text(rng, lines: list[tuple[str, FontEntry, int, tuple]], align: str,
                stroke_w: int, stroke_rgb: tuple, shadow: dict | None) -> np.ndarray:
    """Antialiased text block (fill, outline, drop shadow) as premultiplied RGBA."""
    sh_off = (shadow["dx"], shadow["dy"]) if shadow else (0, 0)
    margin = stroke_w + max(abs(sh_off[0]), abs(sh_off[1])) + (shadow or {}).get("blur", 0) * 2 + 4
    rendered = []
    for text, entry, size, fill in lines:
        font = get_font(entry, size)
        l, t, r, b = font.getbbox(text, stroke_width=stroke_w)
        w, h = r - l + 2, max(b - t, size) + 2
        img = Image.new("RGB", (w, h + 2 * stroke_w))
        ImageDraw.Draw(img).text((1 - l, 1 - t), text, font=font, fill=(255, 0, 0),
                                 stroke_width=stroke_w, stroke_fill=(0, 255, 0))
        a = np.asarray(img, dtype=np.float32) / 255.0
        fill_c, str_c = a[..., 0], a[..., 1]
        alpha = np.clip(fill_c + str_c, 0, 1)
        prem = (fill_c[..., None] * (np.array(fill, np.float32) / 255.0)
                + str_c[..., None] * (np.array(stroke_rgb, np.float32) / 255.0))
        rendered.append((np.dstack([prem, alpha]).astype(np.float32), int(size * 0.3)))
    width = max(r.shape[1] for r, _ in rendered) + 2 * margin
    height = sum(r.shape[0] + gap for r, gap in rendered) + 2 * margin
    canvas = np.zeros((height, width, 4), np.float32)
    y = margin
    for arr, gap in rendered:
        h, w, _ = arr.shape
        if align == "left":
            x = margin
        elif align == "right":
            x = width - margin - w
        else:
            x = (width - w) // 2
        canvas[y:y + h, x:x + w] = arr + canvas[y:y + h, x:x + w] * (1 - arr[..., 3:4])
        y += h + gap
    if shadow:
        a = canvas[..., 3]
        sa = np.zeros_like(a)
        dx, dy = sh_off
        H, W = a.shape
        sa[max(dy, 0):H + min(dy, 0), max(dx, 0):W + min(dx, 0)] = \
            a[max(-dy, 0):H - max(dy, 0), max(-dx, 0):W - max(dx, 0)]
        if shadow.get("blur"):
            im = Image.fromarray((sa * 255 + 0.5).astype(np.uint8))
            sa = np.asarray(im.filter(ImageFilter.GaussianBlur(shadow["blur"])),
                            dtype=np.float32) / 255.0
        sa = sa * shadow["alpha"]
        sc = np.array(shadow["rgb"], np.float32) / 255.0
        sprem = np.dstack([sa[..., None] * sc, sa])
        canvas = canvas + sprem * (1 - canvas[..., 3:4])
    return canvas


def text_style(rng) -> tuple[int, tuple, dict | None, dict]:
    stroke_w = int(rng.integers(1, 4)) if rng.random() < 0.65 else 0
    v = int(rng.integers(0, 50))
    stroke_rgb = (v, v, v) if rng.random() < 0.7 else tuple(int(c) for c in rng.integers(0, 90, 3))
    shadow = None
    if rng.random() < 0.5:
        shadow = {
            "dx": int(rng.integers(1, 5)) * int(rng.choice([-1, 1]) if rng.random() < 0.2 else 1),
            "dy": int(rng.integers(1, 5)),
            "alpha": 1.0 if rng.random() < 0.5 else float(rng.uniform(0.6, 0.9)),
            "blur": int(rng.integers(1, 3)) if rng.random() < 0.3 else 0,
            "rgb": (0, 0, 0) if rng.random() < 0.8 else tuple(int(c) for c in rng.integers(0, 60, 3)),
        }
    meta = {"stroke_width": stroke_w, "stroke_rgb": list(stroke_rgb), "shadow": shadow}
    return stroke_w, stroke_rgb, shadow, meta


def choose_font(rng, fonts, cjk: bool) -> FontEntry:
    pool = [f for f in fonts if f.cjk == cjk] or [f for f in fonts if not f.cjk]
    return pool[int(rng.integers(len(pool)))]


def make_text_block(rng, fonts, mode: str, H: int, W: int):
    """mode: line | block | roll. Returns (canvas, meta, used fonts)."""
    has_cjk = any(f.cjk for f in fonts)
    cjk = has_cjk and rng.random() < 0.3
    font = choose_font(rng, fonts, cjk)
    font2 = choose_font(rng, fonts, cjk) if rng.random() < 0.4 else font
    fill = pick_fill(rng)
    fill2 = fill if rng.random() < 0.6 else pick_fill(rng)
    lines = []
    if mode == "line":
        size = int(rng.integers(16, 65))
        r = rng.random()
        if r < 0.45:
            text = rng.choice(TITLES_JA if cjk else TITLES)
        elif r < 0.75:
            text = rng.choice(SUBS) if not cjk else f"{rng.choice(ROLES_JA)} {ja_name(rng)}"
        else:
            role = rng.choice(ROLES_JA) if cjk else rng.choice(ROLES_EN + ROLES_PT)
            text = f"{role}  {ja_name(rng) if cjk else latin_name(rng)}"
        lines.append((text, font, size, fill))
        align = "center"
    else:
        n_groups = int(rng.integers(1, 3)) if mode == "block" else int(rng.integers(4, 10))
        base = int(rng.integers(16, 49))
        role_size = max(16, int(base * rng.uniform(0.6, 1.0)))
        for _ in range(n_groups):
            role = rng.choice(ROLES_JA) if cjk else rng.choice(ROLES_EN + ROLES_PT)
            lines.append((role, font2, role_size, fill2))
            for _ in range(int(rng.integers(1, 4))):
                lines.append((ja_name(rng) if cjk else latin_name(rng), font, base, fill))
        align = str(rng.choice(["center", "left", "right"], p=[0.6, 0.2, 0.2]))
    stroke_w, stroke_rgb, shadow, smeta = text_style(rng)
    canvas = render_text(rng, lines, align, stroke_w, stroke_rgb, shadow)
    used = {font, font2}
    meta = {"lines": [ln[0] for ln in lines], "sizes": sorted({ln[2] for ln in lines}),
            "fill": list(fill), "align": align, "cjk": cjk,
            "fonts": [f"{f.family} {f.style}" for f in sorted(used, key=lambda f: (f.family, f.style))],
            **smeta}
    return canvas, meta, used


# ---- outlined shapes animated on 2s/3s


def _blob(rng, r: float, n: int = 40) -> np.ndarray:
    th = np.linspace(0, 2 * np.pi, n, endpoint=False)
    rad = np.ones(n)
    for k in range(2, 5):
        rad += rng.uniform(0, 0.18) * np.cos(k * th + rng.uniform(0, 2 * np.pi))
    sx, sy = rng.uniform(0.6, 1.4, 2)
    return np.stack([r * rad * np.cos(th) * sx, r * rad * np.sin(th) * sy], axis=1)


def _poly(rng, r: float) -> np.ndarray:
    n = int(rng.integers(3, 7))
    th = np.sort(rng.uniform(0, 2 * np.pi, n))
    rad = r * rng.uniform(0.6, 1.1, n)
    return np.stack([rad * np.cos(th), rad * np.sin(th)], axis=1)


def make_puppet(rng, size: float) -> dict:
    parts = []
    n_parts = int(rng.integers(3, 8))
    for k in range(n_parts):
        r = size * rng.uniform(0.08, 0.25)
        shape = _blob(rng, r) if rng.random() < 0.6 else _poly(rng, r)
        center = rng.uniform(-0.3, 0.3, 2) * size
        pivot = center + rng.uniform(-1, 1, 2) * r
        parts.append({"type": "shape", "pts": shape + center, "pivot": pivot,
                      "fill": tuple(int(c) for c in rng.integers(40, 256, 3)),
                      "outline_w": int(rng.integers(1, 4)), "animated": rng.random() < 0.6})
    for _ in range(int(rng.integers(0, 5))):
        start = rng.uniform(-0.3, 0.3, 2) * size
        n = int(rng.integers(3, 6))
        steps = rng.normal(0, size * 0.07, (n - 1, 2)).cumsum(axis=0)
        pts = np.vstack([start, start + steps])
        parts.append({"type": "line", "pts": pts, "pivot": start,
                      "width": int(rng.integers(1, 3)), "animated": rng.random() < 0.7})
    if not any(p["animated"] for p in parts):
        parts[0]["animated"] = True
    v = int(rng.integers(0, 45))
    return {"parts": parts, "outline_rgb": (v, v, int(min(255, v + rng.integers(0, 40)))),
            "size": size}


def make_poses(rng, puppet: dict, n_poses: int) -> list[list[tuple[float, np.ndarray]]]:
    poses = []
    for k in range(n_poses):
        pose = []
        for p in puppet["parts"]:
            if k == 0 or not p["animated"]:
                pose.append((0.0, np.zeros(2)))
            else:
                ang = math.radians(rng.uniform(-28, 28))
                tr = rng.uniform(-0.08, 0.08, 2) * puppet["size"]
                pose.append((ang, tr))
        poses.append(pose)
    return poses


def render_pose(puppet: dict, pose, canvas: int, ss: int | None = None) -> np.ndarray:
    ss = ss or (4 if canvas <= 400 else 3)
    S = canvas * ss
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    c = canvas / 2.0
    oc = puppet["outline_rgb"] + (255,)
    for p, (ang, tr) in zip(puppet["parts"], pose):
        ca, sa = math.cos(ang), math.sin(ang)
        rel = p["pts"] - p["pivot"]
        rot = np.stack([rel[:, 0] * ca - rel[:, 1] * sa, rel[:, 0] * sa + rel[:, 1] * ca], 1)
        pts = (rot + p["pivot"] + tr + c) * ss
        xy = [tuple(v) for v in pts]
        if p["type"] == "shape":
            d.polygon(xy, fill=p["fill"] + (255,), outline=oc, width=p["outline_w"] * ss)
        else:
            d.line(xy, fill=oc, width=p["width"] * ss, joint="curve")
    a = np.asarray(img, dtype=np.float32) / 255.0
    prem = np.dstack([a[..., :3] * a[..., 3:4], a[..., 3:4]])
    return prem.reshape(canvas, ss, canvas, ss, 4).mean(axis=(1, 3)).astype(np.float32)


# --------------------------------------------------------------------------
# Camera


def make_camera(rng, n: int) -> list[tuple[float, float]]:
    mag = math.exp(rng.uniform(math.log(CAM_MIN), math.log(CAM_MAX)))
    r = rng.random()
    if r < 0.35:
        ang = 0.0 if rng.random() < 0.5 else math.pi
    elif r < 0.55:
        ang = math.pi / 2 if rng.random() < 0.5 else -math.pi / 2
    else:
        ang = rng.uniform(-math.pi, math.pi)
    vary = rng.random() < 0.5
    g = rng.uniform(-0.04, 0.04) if vary else 0.0
    da = math.radians(rng.uniform(-1.5, 1.5)) if vary else 0.0
    steps = []
    for t in range(n):
        m = min(max(mag * (1 + g * (t - n / 2)), CAM_MIN + 0.01), CAM_MAX)
        a = ang + da * (t - n / 2)
        steps.append((q(m * math.cos(a)), q(m * math.sin(a))))
    return steps


def cumulative(steps) -> list[tuple[float, float]]:
    out = [(0.0, 0.0)]
    for dx, dy in steps:
        out.append((out[-1][0] + dx, out[-1][1] + dy))
    return out


# --------------------------------------------------------------------------
# Sample


@dataclass
class Sample:
    kind: str
    size: tuple[int, int]
    bg_img: Image.Image | None
    bg_flat: int
    zoom: float
    base: tuple[float, float]
    cam: list                 # 7 steps of the render (camera)
    C: list                   # cumulative content offset per render frame
    layers: list
    kept: int                 # first kept render frame
    source: dict
    fonts: set
    codec: dict
    extra: dict = field(default_factory=dict)

    def background(self, i: int) -> np.ndarray:
        W, H = self.size
        if self.bg_img is None:
            return np.full((H, W, 3), self.bg_flat / 255.0, np.float32)
        cx, cy = self.C[i]
        s = self.zoom
        data = (1 / s, 0, (self.base[0] - cx) / s, 0, 1 / s, (self.base[1] - cy) / s)
        img = self.bg_img.transform((W, H), Image.Transform.AFFINE, data,
                                    resample=Image.Resampling.BICUBIC)
        return np.asarray(img, dtype=np.float32) / 255.0

    def frame(self, i: int) -> np.ndarray:
        W, H = self.size
        out = self.background(i)
        for L in self.layers:
            op = L.opacity[i]
            if op <= 0:
                continue
            r = L.render(i, H, W)
            out = out * (1 - r[..., 3:4] * op) + r[..., :3] * op
        return (np.clip(out, 0, 1) * 255 + 0.5).astype(np.uint8)


def sample_rng(seed: int, split: str, index: int) -> np.random.Generator:
    return np.random.default_rng([int(seed), SPLITS.get(split, 7), int(index)])


def build_sample(rng, bg_provider, fonts, kind: str | None = None,
                 codec: str | None = None, camera=None) -> Sample:
    if kind is None:
        names, probs = zip(*KINDS)
        kind = str(rng.choice(names, p=probs))
    if codec is None:
        codec = "x264" if rng.random() < 0.7 else "mpeg2"
    if codec == "x264":
        codec_meta = {"name": "x264", "crf": round(float(rng.uniform(18, 28)), 1)}
    else:
        codec_meta = {"name": "mpeg2", "kbps": int(rng.integers(4000, 8001)),
                      "size": list(MPEG2_SIZE)}
    kept = int(rng.integers(2, 4))
    n_steps = RENDER_FRAMES - 1
    extra: dict = {}

    rolling_black = kind == "rolling_text" and rng.random() < 0.5
    roll = None
    if kind == "rolling_text":
        r = float(rng.integers(1, 9)) if rng.random() < 0.5 else q(rng.uniform(CAM_MIN, 8.0))
        roll = (0.0, -r)
    if rolling_black:
        cam = [roll] * n_steps
    elif camera is not None:
        cam = [(q(c[0]), q(c[1])) for c in camera]
    else:
        cam = make_camera(rng, n_steps)
        if roll is not None:
            for _ in range(50):
                if all(math.hypot(roll[0] - c[0], roll[1] - c[1]) >= 1.0 for c in cam) \
                        and abs(roll[1]) >= 1.0:
                    break
                r = q(rng.uniform(1.0, 8.0))
                roll = (0.0, -r)
                cam = make_camera(rng, n_steps)
    C = cumulative(cam)

    bg_img, source, bg_flat = None, {"path": None, "time": None}, 0
    if rolling_black:
        bg_flat = int(rng.integers(0, 10))
        # Size of the picture comes from a real source even on black.
        ref, _ = bg_provider(rng)
        W, H = ref.size
    else:
        bg_img, source = bg_provider(rng)
        W, H = bg_img.size
    W, H = W - W % 2, H - H % 2
    xs, ys = [c[0] for c in C], [c[1] for c in C]
    rx, ry = max(xs) - min(xs), max(ys) - min(ys)
    zoom = max(1.06, 1 + (rx + 10) / W, 1 + (ry + 10) / H)
    if bg_img is not None:
        sw, sh = bg_img.size
        zoom = max(zoom, W / sw, H / sh)
        # Feasible base so every frame's crop stays inside the zoomed source.
        bx_lo, bx_hi = max(xs), sw * zoom - W + min(xs)
        by_lo, by_hi = max(ys), sh * zoom - H + min(ys)
        base = (float(rng.uniform(bx_lo, max(bx_lo, bx_hi))),
                float(rng.uniform(by_lo, max(by_lo, by_hi))))
    else:
        base = (0.0, 0.0)

    s = Sample(kind=kind, size=(W, H), bg_img=bg_img, bg_flat=bg_flat, zoom=zoom,
               base=base, cam=cam, C=C, layers=[], kept=kept, source=source,
               fonts=set(), codec=codec_meta, extra=extra)
    F = RENDER_FRAMES

    def fixed_text(mode: str, opacity=None, fade=None):
        canvas, meta, used = make_text_block(rng, fonts, mode, H, W)
        h, w, _ = canvas.shape
        r = rng.random()
        if r < 0.4:   # subtitle / lower third
            x = (W - w) / 2 + rng.uniform(-0.2, 0.2) * W
            y = H - h - rng.uniform(0.02, 0.12) * H
        elif r < 0.6:  # centered title
            x, y = (W - w) / 2, (H - h) / 2 + rng.uniform(-0.25, 0.25) * H
        else:          # anywhere / corners
            x, y = rng.uniform(-0.05 * w, max(1, W - 0.95 * w)), rng.uniform(-0.05 * h, max(1, H - 0.95 * h))
        pos = (float(int(x)), float(int(y)))
        op = opacity if opacity is not None else [1.0] * F
        meta = {"kind": "text_fixed", "pos": list(pos), **meta}
        if fade:
            meta["fade"] = fade
            meta["opacity_kept"] = [round(o, 4) for o in op[kept:kept + KEPT]]
        s.layers.append(Layer("text_fixed", "fixed", [canvas], [0] * F, [pos] * F, op, meta))
        s.fonts |= used

    def rolling_text(motion: str, vec):
        canvas, meta, used = make_text_block(rng, fonts, "roll", H, W)
        h, w, _ = canvas.shape
        x0 = float(int((W - w) / 2 + rng.uniform(-0.25, 0.25) * W))
        travel = vec[1] * kept
        y0 = q(rng.uniform(-0.6 * h, H * 0.6) - travel)
        pos = [(x0, y0 + vec[1] * i) for i in range(F)]
        meta = {"kind": "text_roll" if motion == "own" else "text_roll_camera",
                "roll": list(vec), "pos0": [x0, y0], **meta}
        s.layers.append(Layer(meta["kind"], motion, [canvas], [0] * F, pos, [1.0] * F, meta))
        s.fonts |= used

    def puppet_layer():
        size = H * rng.uniform(0.15, 0.45)
        pup = make_puppet(rng, size)
        n = int(rng.choice([2, 3]))
        phase = int(rng.integers(0, n))
        pose_of = [(i + phase) // n for i in range(F)]
        n_poses = max(pose_of) + 1
        poses = make_poses(rng, pup, n_poses)
        canvas = int(size * 1.9)
        locals_ = [render_pose(pup, p, canvas) for p in poses]
        x0 = rng.uniform(-0.2 * canvas, W - 0.8 * canvas)
        y0 = rng.uniform(-0.2 * canvas, H - 0.8 * canvas)
        pos = [(q(x0) + C[i][0], q(y0) + C[i][1]) for i in range(F)]
        meta = {"kind": "outline", "on": n, "phase": phase,
                "pose_kept": pose_of[kept:kept + KEPT], "size": round(size, 1),
                "parts": len(pup["parts"]), "pos0": [q(x0), q(y0)]}
        s.layers.append(Layer("outline", "pose", locals_, pose_of, pos, [1.0] * F, meta))

    if kind == "static_text":
        for _ in range(int(rng.integers(1, 4))):
            fixed_text(str(rng.choice(["line", "block"], p=[0.6, 0.4])))
    elif kind == "rolling_text":
        if rolling_black:
            extra["background"] = "black"
            rolling_text("camera", roll)
            if rng.random() < 0.3:
                fixed_text("line")
        else:
            extra["background"] = "pan"
            rolling_text("own", roll)
    elif kind == "fading_text":
        if rng.random() < 0.3:
            fixed_text("line")
        for _ in range(int(rng.integers(1, 3))):
            mode = str(rng.choice(["fade_in", "fade_out", "pop_in"]))
            if mode == "pop_in":
                k = int(rng.choice([kept + 1, kept + 2, kept + 3], p=[0.25, 0.5, 0.25]))
                op = [0.0 if i < k else 1.0 for i in range(F)]
                fade = {"mode": mode, "at_frame": k - kept}
            else:
                dur = int(rng.integers(2, 6))
                start = int(rng.integers(kept - dur + 1, kept + 3))
                ramp = [min(max((i - start) / dur, 0.0), 1.0) for i in range(F)]
                op = ramp if mode == "fade_in" else [1.0 - v for v in ramp]
                fade = {"mode": mode, "start_frame": start - kept, "frames": dur}
            fixed_text(str(rng.choice(["line", "block"], p=[0.7, 0.3])), op, fade)
    elif kind == "outlines":
        for _ in range(int(rng.integers(1, 4))):
            puppet_layer()
    elif kind == "text_outlines":
        for _ in range(int(rng.integers(1, 3))):
            puppet_layer()
        for _ in range(int(rng.integers(1, 3))):
            fixed_text(str(rng.choice(["line", "block"])))
    else:
        raise ValueError(kind)
    return s


# --------------------------------------------------------------------------
# Labels


def owners(covs: list, H: int, W: int) -> np.ndarray:
    """Top-most layer owning each pixel: 0 background, i+1 layer i, -1 edge."""
    owner = np.zeros((H, W), np.int16)
    decided = np.zeros((H, W), bool)
    for i in reversed(range(len(covs))):
        c = covs[i]
        if c is None:
            continue
        hi = ~decided & (c >= COV_HI)
        mid = ~decided & (c > COV_LO) & (c < COV_HI)
        owner[hi] = i + 1
        owner[mid] = -1
        decided |= hi | mid
    return owner


def step_label(s: Sample, t: int, clean_t: np.ndarray, clean_t1: np.ndarray) -> np.ndarray:
    W, H = s.size
    cam = s.cam[t]
    n = len(s.layers)
    cov_t: list = [None] * n
    cov_t1: list = [None] * n
    cls = np.full((H, W), -1, np.int8)
    changed_t1 = np.zeros((H, W), bool)
    own_cls: list = [None] * n
    for i, L in enumerate(s.layers):
        if L.opacity[t] <= 0 and L.opacity[t + 1] <= 0:
            continue
        A = L.render(t, H, W)
        B = L.render(t + 1, H, W)
        cov_t[i], cov_t1[i] = A[..., 3], B[..., 3]
        if L.motion in ("own", "pose"):
            Ccam = L.render(t + 1, H, W, (-cam[0], -cam[1]))
            D = L.render(t, H, W, cam)
            dc_t, df = maxabs(Ccam, A), maxabs(B, A)
            c = np.full((H, W), -1, np.int8)
            if L.motion == "pose":
                c[dc_t <= SAME_THR] = LABEL_CAMERA
            c[(dc_t > OWN_THR) & (df > OWN_THR)] = LABEL_OWN
            ch = (maxabs(B, D) > OWN_THR) & (df > OWN_THR)
            own_cls[i] = (c, ch)
    o_t = owners(cov_t, H, W)
    o_t1 = owners(cov_t1, H, W)
    cls[o_t == 0] = LABEL_CAMERA
    for i, L in enumerate(s.layers):
        m = o_t == i + 1
        if not m.any() and own_cls[i] is None:
            continue
        if L.motion == "fixed":
            cls[m] = LABEL_FIXED
        elif L.motion == "camera":
            cls[m] = LABEL_CAMERA
        elif own_cls[i] is not None:
            c, ch = own_cls[i]
            cls[m] = c[m]
            changed_t1 |= (o_t1 == i + 1) & ch

    yy, xx = np.mgrid[0:H, 0:W]
    dx = np.where(cls == LABEL_FIXED, xx, np.rint(xx + cam[0]).astype(np.int64))
    dy = np.where(cls == LABEL_FIXED, yy, np.rint(yy + cam[1]).astype(np.int64))
    is2 = cls == LABEL_OWN
    dx = np.where(is2, xx, dx)
    dy = np.where(is2, yy, dy)
    inside = (dx >= 0) & (dx < W) & (dy >= 0) & (dy < H)
    dxc, dyc = np.clip(dx, 0, W - 1), np.clip(dy, 0, H - 1)
    follows = (cls == LABEL_CAMERA) | (cls == LABEL_FIXED)
    same_owner = o_t1[dyc, dxc] == o_t
    appear = changed_t1[dyc, dxc]
    lab = cls.astype(np.int16)
    lab[follows & appear] = LABEL_OWN
    lab[follows & ~appear & ~same_owner] = -1
    lab[follows & ~inside] = -1
    std_t = luma_std3(clean_t.astype(np.float32))
    std_t1 = luma_std3(clean_t1.astype(np.float32))[dyc, dxc]
    lab[(std_t < FLAT_STD) & (std_t1 < FLAT_STD)] = -1
    out = np.where(lab < 0, LABEL_IGNORE, lab).astype(np.uint8)
    return out


# --------------------------------------------------------------------------
# Codec round trip


def codec_roundtrip(frames: list[np.ndarray], codec: dict, workdir: Path) -> list[np.ndarray]:
    H, W, _ = frames[0].shape
    raw = b"".join(np.ascontiguousarray(f).tobytes() for f in frames)
    if codec["name"] == "x264":
        args = ["-c:v", "libx264", "-preset", "medium", "-tune", "animation",
                "-crf", str(codec["crf"]), "-pix_fmt", "yuv420p", "-threads", "1",
                "-x264-params", "log-level=error"]
        ext = ".mkv"
    else:
        k = codec["kbps"]
        args = ["-c:v", "mpeg2video", "-b:v", f"{k}k", "-maxrate", f"{int(k * 1.5)}k",
                "-bufsize", f"{k * 2}k", "-g", "15", "-bf", "2", "-pix_fmt", "yuv420p",
                "-threads", "1"]
        ext = ".mpg"
    enc = workdir / f"roundtrip{ext}"
    subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-f", "rawvideo",
                    "-pix_fmt", "rgb24", "-s", f"{W}x{H}", "-r", FPS, "-i", "-", *args,
                    str(enc)], input=raw, check=True)
    dec = subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-threads", "1",
                          "-i", str(enc), "-f", "rawvideo", "-pix_fmt", "rgb24", "-"],
                         capture_output=True, check=True).stdout
    enc.unlink(missing_ok=True)
    n = len(dec) // (W * H * 3)
    if n < len(frames):
        raise RuntimeError(f"decoded {n} of {len(frames)} frames")
    arr = np.frombuffer(dec[: len(frames) * W * H * 3], np.uint8).reshape(len(frames), H, W, 3)
    return [a.copy() for a in arr]


# --------------------------------------------------------------------------
# Full render


@dataclass
class Rendered:
    sample: Sample
    clean: list               # 8 clean frames at render size
    labels: list              # 3 labels at render size (kept steps)
    stored_clean: list        # 4 clean frames at stored size
    stored_labels: list       # 3 labels at stored size
    decoded: list | None      # 4 decoded frames at stored size
    meta: dict


def render_sample(rng, bg_provider, fonts, kind=None, codec=None, camera=None,
                  do_codec: bool = True, workdir: Path | None = None) -> Rendered:
    s = build_sample(rng, bg_provider, fonts, kind, codec, camera)
    clean = [s.frame(i) for i in range(RENDER_FRAMES)]
    k = s.kept
    labels = [step_label(s, t, clean[t], clean[t + 1]) for t in range(k, k + KEPT - 1)]
    W, H = s.size
    if s.codec["name"] == "mpeg2":
        sw, sh = MPEG2_SIZE
        to_enc = [np.asarray(Image.fromarray(f).resize(MPEG2_SIZE, Image.Resampling.BICUBIC))
                  for f in clean]
        st_labels = [np.asarray(Image.fromarray(l).resize(MPEG2_SIZE, Image.Resampling.NEAREST))
                     for l in labels]
        scale = (sw / W, sh / H)
    else:
        sw, sh = W, H
        to_enc = clean
        st_labels = labels
        scale = (1.0, 1.0)
    decoded = None
    if do_codec:
        with tempfile.TemporaryDirectory(dir=workdir) as td:
            decoded = codec_roundtrip(to_enc, s.codec, Path(td))[k:k + KEPT]
    cam_kept = [[round(c[0] * scale[0], 6), round(c[1] * scale[1], 6)] for c in s.cam[k:k + KEPT - 1]]
    meta = {
        "size": [sw, sh],
        "source": s.source,
        "camera": cam_kept,
        "layers": [L.meta for L in s.layers],
        "fonts": sorted({f"{f.family} {f.style} ({Path(f.file).name})" for f in s.fonts}),
        "codec": s.codec,
        "kind": s.kind,
        "render": {
            "size": [W, H], "frames": RENDER_FRAMES, "kept_from": k,
            "camera_render_px": [list(c) for c in s.cam[k:k + KEPT - 1]],
            "zoom": round(s.zoom, 5), "background": s.extra.get("background", "pan"),
        },
    }
    return Rendered(s, clean, labels, to_enc[k:k + KEPT], st_labels, decoded, meta)


def write_sample(out_dir: Path, r: Rendered) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    for i, f in enumerate(r.decoded):
        Image.fromarray(f).save(out_dir / f"frame_{i}.png", compress_level=4)
    for i, l in enumerate(r.stored_labels):
        Image.fromarray(l, mode=None).save(out_dir / f"label_{i}.png", compress_level=6)
    tmp = out_dir / "meta.json.tmp"
    tmp.write_text(json.dumps(r.meta, ensure_ascii=False, indent=1))
    os.replace(tmp, out_dir / "meta.json")


# --------------------------------------------------------------------------
# Driver

_G: dict = {}


def _init_worker(out: str, seed: int, bg_cache: str | None, synthetic: tuple | None):
    _G["out"] = Path(out)
    _G["seed"] = seed
    _G["fonts"] = discover_fonts()
    if synthetic:
        _G["bg"] = synthetic_background(*synthetic)
    else:
        _G["bg"] = SourcePool(Path(bg_cache))


def _job(task: tuple[str, int]) -> tuple[str, int, str, str]:
    split, idx = task
    d = _G["out"] / split / f"{idx:05d}"
    if (d / "meta.json").is_file():
        return split, idx, "skip", ""
    try:
        rng = sample_rng(_G["seed"], split, idx)
        r = render_sample(rng, _G["bg"], _G["fonts"], workdir=None)
        write_sample(d, r)
        return split, idx, "done", r.meta["kind"]
    except Exception as e:  # keep the batch going, report at the end
        return split, idx, "error", f"{type(e).__name__}: {e}"


def generate(out: Path, n_train: int, n_val: int, seed: int, workers: int = 4,
             bg_cache: Path | None = None, synthetic: tuple | None = None,
             quiet: bool = False) -> Counter:
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    bg_cache = bg_cache or out / "_bg_cache"
    tasks = [("train", i) for i in range(n_train)] + [("val", i) for i in range(n_val)]
    stats: Counter = Counter()
    errors = []
    t0 = time.time()
    init = (str(out), seed, str(bg_cache), synthetic)
    if workers <= 1:
        _init_worker(*init)
        it = map(_job, tasks)
        pool = None
    else:
        pool = mp.get_context("fork").Pool(workers, initializer=_init_worker, initargs=init)
        it = pool.imap_unordered(_job, tasks, chunksize=1)
    try:
        for n, (split, idx, status, info) in enumerate(it, 1):
            stats[status] += 1
            if status == "error":
                errors.append((split, idx, info))
                print(f"ERROR {split}/{idx:05d}: {info}", flush=True)
            if not quiet and (n % 25 == 0 or n == len(tasks)):
                el = time.time() - t0
                done = stats["done"]
                rate = el / done if done else 0
                left = (len(tasks) - n) * rate
                print(f"[{n}/{len(tasks)}] done={done} skip={stats['skip']} "
                      f"err={stats['error']} {rate:.2f}s/sample eta={left / 60:.1f}min", flush=True)
    finally:
        if pool is not None:
            pool.close()
            pool.join()
    return stats


LABEL_COLORS = {0: (40, 120, 255), 1: (255, 60, 60), 2: (40, 220, 80)}


def colorize(frame: np.ndarray, label: np.ndarray) -> np.ndarray:
    gray = np.asarray(Image.fromarray(frame).convert("L"), dtype=np.float32)[..., None]
    out = np.repeat(gray * 0.35, 3, axis=2)
    for v, c in LABEL_COLORS.items():
        m = label == v
        out[m] = 0.25 * gray[m] + 0.75 * np.array(c, np.float32)
    return out.clip(0, 255).astype(np.uint8)


def make_previews(out: Path, panel_w: int = 960) -> list[Path]:
    out = Path(out)
    prev = out / "previews"
    prev.mkdir(exist_ok=True)
    wanted: dict[str, Path] = {}
    variants = {}
    for split in ("train", "val"):
        for d in sorted((out / split).glob("[0-9]*")):
            mp_ = d / "meta.json"
            if not mp_.is_file():
                continue
            m = json.loads(mp_.read_text())
            key = m["kind"]
            if key == "rolling_text":
                key = f"rolling_text_{m['render'].get('background', 'pan')}"
            if key not in variants:
                variants[key] = d
        if len(variants) >= 6:
            break
    paths = []
    for key, d in sorted(variants.items()):
        f1 = np.asarray(Image.open(d / "frame_1.png").convert("RGB"))
        f2 = np.asarray(Image.open(d / "frame_2.png").convert("RGB"))
        l1 = np.asarray(Image.open(d / "label_1.png"))
        panels = [f1, colorize(f1, l1), f2]
        h, w, _ = f1.shape
        ph = int(round(h * panel_w / w))
        ims = [Image.fromarray(p).resize((panel_w, ph), Image.Resampling.LANCZOS
                                         if p is not panels[1] else Image.Resampling.NEAREST)
               for p in panels]
        canvas = Image.new("RGB", (panel_w * 3 + 16, ph), (20, 20, 20))
        for i, im in enumerate(ims):
            canvas.paste(im, (i * (panel_w + 8), 0))
        p = prev / f"{key}.png"
        canvas.save(p)
        paths.append(p)
    return paths


def summarize(out: Path) -> dict:
    out = Path(out)
    summ: dict = {"splits": {}, "kinds": Counter(), "codecs": Counter(), "variants": Counter()}
    for split in ("train", "val"):
        n = 0
        for mpath in (out / split).glob("*/meta.json"):
            m = json.loads(mpath.read_text())
            n += 1
            summ["kinds"][m["kind"]] += 1
            summ["codecs"][m["codec"]["name"]] += 1
            if m["kind"] == "rolling_text":
                summ["variants"][m["render"].get("background", "pan")] += 1
        summ["splits"][split] = n
    total = sum(f.stat().st_size for f in out.rglob("*") if f.is_file()
                and "_bg_cache" not in f.parts)
    summ["bytes"] = total
    return summ


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--train", type=int, default=1500)
    ap.add_argument("--val", type=int, default=300)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--bg-cache", type=Path, default=None,
                    help="decoded background pictures (default <out>/_bg_cache)")
    ap.add_argument("--no-previews", action="store_true")
    args = ap.parse_args(argv)
    fonts = discover_fonts()
    print(f"fonts: {len(fonts)} ({sum(f.cjk for f in fonts)} CJK): "
          + ", ".join(f"{f.family} {f.style}" for f in fonts), flush=True)
    stats = generate(args.out, args.train, args.val, args.seed, args.workers, args.bg_cache)
    print(f"run: {dict(stats)}", flush=True)
    if not args.no_previews:
        for p in make_previews(args.out):
            print(f"preview: {p}")
    s = summarize(args.out)
    print(json.dumps({"splits": s["splits"], "kinds": dict(s["kinds"]),
                      "rolling_background": dict(s["variants"]),
                      "codecs": dict(s["codecs"]), "gb": round(s["bytes"] / 1e9, 2)}))
    return 1 if stats.get("error") else 0


if __name__ == "__main__":
    raise SystemExit(main())
