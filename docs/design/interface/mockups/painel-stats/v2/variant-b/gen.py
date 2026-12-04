# Variant B, "pipeline": the picture's path as a vertical chain of stages (decoding, restoration,
# interpolation, display). A lit node is a stage that works on the picture now; a hollow node is a
# stage that is off, with its one-phrase reason. The dotted connectors carry the picture rate:
# dot spacing is the rate (sparse at 23,976, dense at 165), so the shape alone shows where the
# picture stops being enhanced. Renders one page per state over the clean frame with headless
# Chrome, as ../../gen.py does. `--at X,Y` moves the panel (used to check it over bright picture);
# `--out DIR` writes elsewhere.
import json, pathlib, subprocess, sys, tempfile

S = pathlib.Path(__file__).resolve().parent
BASE = S.parents[1]                                   # painel-stats/
FONTS = S.parents[6] / "crates/rpv/assets/fonts"
FRAME = BASE / "0-quadro-limpo.png"
for p in (FONTS / "Newsreader-VF.ttf", FONTS / "Newsreader-Italic-VF.ttf", FRAME, BASE / "numbers.json"):
    assert p.exists(), p
N = json.load(open(BASE / "numbers.json"))

args = sys.argv[1:]
AT = (96, 72)
OUT = S
if "--at" in args:
    AT = tuple(int(v) for v in args[args.index("--at") + 1].split(","))
if "--out" in args:
    OUT = pathlib.Path(args[args.index("--out") + 1])
    OUT.mkdir(parents=True, exist_ok=True)

# Words. Existing Msg wording reused where it exists (Interpolação, Tela/Display, Anime, Câmera,
# {} bits); the rest is new and listed in strings.md.
T = {
    "decode":  ["Decodificação", "Decoding", "解码", "デコード"],
    "restore": ["Restauração", "Restoration", "修复", "修復"],
    "interp":  ["Interpolação", "Interpolation", "插帧", "フレーム補間"],
    "screen":  ["Tela", "Display", "显示器", "ディスプレイ"],
    "anime":   ["Anime", "Anime", "动画", "アニメ"],
    "camera":  ["Câmera", "Camera", "运镜", "カメラワーク"],
    "bits":    ["{} bits", "{} bits", "{} 位", "{} ビット"],
    "invented": ["{} inventados/s", "{} invented/s", "插入 {} 帧/秒", "生成 {} 枚/秒"],
    "late":    ["{} atrasados", "{} late", "延迟 {}", "遅延 {}"],
    "missed":  ["{} perdidas", "{} missed", "丢失 {}", "欠落 {}"],
    "yields":  ["cede à restauração 2x", "yields to 2x restoration", "让位于 2x 修复", "2x 修復を優先"],
    "gaveup":  ["2x não deu conta", "2x couldn’t keep up", "2x 跟不上", "2x は追いつけず"],
}
LANGS = {"pt": 0, "en": 1, "zh": 2, "ja": 3}
HTML_LANG = {"pt": "pt-BR", "en": "en", "zh": "zh-Hans", "ja": "ja"}
CJK = {  # the renderer's own fallback order (UiLang::cjk_families)
    "zh": "'Noto Serif CJK SC','Noto Sans CJK SC','Noto Serif CJK JP','Noto Sans CJK JP'",
}
CJK_DEFAULT = "'Noto Serif CJK JP','Noto Sans CJK JP','Noto Serif CJK SC','Noto Sans CJK SC'"


def t(key, lang, value=None):
    s = T[key][LANGS[lang]]
    return s.replace("{}", str(value), 1) if value is not None else s


def dec(text, lang):
    """A pt decimal ("3,7") in the language's convention."""
    return text if lang == "pt" else text.replace(",", ".")


AMBER = "rgba(236,184,110,.95)"
CSS = f"""
@font-face {{ font-family: N; src: url('file://{FONTS}/Newsreader-VF.ttf'); font-weight: 200 800; font-style: normal; }}
@font-face {{ font-family: N; src: url('file://{FONTS}/Newsreader-Italic-VF.ttf'); font-weight: 200 800; font-style: italic; }}
* {{ box-sizing: border-box; margin: 0; padding: 0; }}
html, body {{ width: 2560px; height: 1440px; overflow: hidden; background: #000; }}
body {{ position: relative; background: url('file://{FRAME}') 0 0 / 2560px 1440px no-repeat;
       color: #fff; font-optical-sizing: auto; font-synthesis: none;
       font-variant-numeric: lining-nums tabular-nums; -webkit-font-smoothing: antialiased; }}
:root {{ --w:#fff; --dim:rgba(255,255,255,.84); --soft:rgba(255,255,255,.72); --faint:rgba(255,255,255,.56);
        --ghost:rgba(255,255,255,.38); --amber:{AMBER}; }}

/* Corner vignette: a vertical gradient times a horizontal mask, the renderer's vignette cell. */
.vig {{ position: absolute; pointer-events: none;
        background: linear-gradient(180deg, rgba(0,0,0,.80) 0%, rgba(0,0,0,.70) 72%, rgba(0,0,0,0) 100%);
        -webkit-mask-image: linear-gradient(90deg, #000 0%, rgba(0,0,0,.85) 50%, transparent 100%); }}

.panel {{ position: absolute; }}
.file {{ font-size: 40px; line-height: 1; font-weight: 400; font-variation-settings: "opsz" 72;
         letter-spacing: -.005em; margin: 0 0 34px 52px; white-space: nowrap; }}

.chain {{ display: grid; grid-template-columns: 52px max-content max-content; column-gap: 0; }}
.chain > * {{ white-space: nowrap; }}

/* A stage: node in the rail, label, then the figure beside it. Every cell but the last row's
   keeps a gap below, where the rail's dotted connector and the rate run down to the next node. */
.rail, .label, .fig {{ position: relative; padding-bottom: 64px; }}
.last {{ padding-bottom: 0; }}
.node {{ position: absolute; left: 13px; top: 13px; width: 16px; height: 16px; border-radius: 50%; background: var(--w); }}
.halo {{ position: absolute; left: 5px; top: 5px; width: 32px; height: 32px; border-radius: 50%; background: rgba(255,255,255,.16); }}
.ring {{ position: absolute; left: 11px; top: 11px; width: 20px; height: 20px; border-radius: 50%;
         border: 2.5px solid var(--amber); }}
.ring.wide {{ left: 4px; top: 4px; width: 34px; height: 34px; border-width: 2px; }}

.label {{ font-size: 36px; line-height: 42px; font-weight: 430; padding-right: 48px; }}
.fig .a {{ font-size: 30px; line-height: 42px; font-weight: 420; color: var(--dim); }}
.fig .b {{ font-size: 24px; line-height: 32px; font-weight: 400; color: var(--faint); margin-top: 2px; }}
.fig .why {{ font-size: 26px; line-height: 34px; font-style: italic; color: var(--amber); margin-top: 2px; }}
.sep {{ color: var(--ghost); padding: 0 .3em; }}
.label.off {{ color: var(--ghost); }}
.fig.off .a {{ color: var(--ghost); }}

/* The connector: dots whose spacing is the picture rate, from below the node to the next one. */
.dots {{ position: absolute; left: 19px; top: 44px; bottom: 6px; width: 4px; overflow: hidden; }}
.dots i {{ position: absolute; left: 0; width: 4px; height: 4px; border-radius: 50%; background: var(--w); }}
.dots.dim i {{ background: rgba(255,255,255,.30); }}
.rate {{ position: absolute; left: 0; top: calc(50% + 19px); transform: translateY(-50%); font-size: 24px; line-height: 1; font-style: italic;
         font-weight: 400; color: var(--faint); }}
.rate.dim {{ color: var(--ghost); }}

/* Restoration cost, one bar per recent frame, under a hairline at one refresh (6,06 ms). */
.spark {{ position: relative; display: inline-block; vertical-align: -3px; margin-left: 18px; width: 141px; height: 24px; }}
.spark i {{ position: absolute; bottom: 0; width: 3px; background: rgba(255,255,255,.62); }}
.spark .lim {{ position: absolute; left: 0; right: 0; height: 1.5px; background: rgba(255,255,255,.28); }}
"""

SPARK_MAX = 8.0         # ms at the spark's full height
BUDGET = 1000 / 165     # one refresh


def spark(ms_mean, seed):
    h = 24
    bars = []
    x = 0
    s = seed
    for k in range(24):
        s = (s * 1103515245 + 12345) & 0x7FFFFFFF
        jitter = ((s >> 8) % 1000) / 1000 - 0.5   # ±0.5
        v = max(0.3, ms_mean * (1 + 0.34 * jitter))
        bars.append(f'<i style="left:{x}px;height:{v / SPARK_MAX * h:.1f}px"></i>')
        x += 6
    lim = h - BUDGET / SPARK_MAX * h
    return f'<span class="spark"><span class="lim" style="top:{lim:.1f}px"></span>{"".join(bars)}</span>'


def dots(rate, length=160):
    gap = 12.0 if rate < 60 else 5.5
    n = int(length // gap) + 1
    return "".join(f'<i style="top:{k * gap:.1f}px"></i>' for k in range(n))


def node(kind):
    if kind == "on":
        return '<span class="halo"></span><span class="node"></span>'
    if kind == "flag":   # on, but stepped down: lit node inside an amber ring
        return '<span class="node"></span><span class="ring wide"></span>'
    return '<span class="ring"></span>'  # off


def stage(kind, label, a, b=None, why=None, out=None):
    """One stage; `out` = (rate text, rate, dim) draws the connector down to the next stage."""
    cls = "off" if kind == "off" else ""
    fig = f'<div class="a">{a}</div>'
    if b:
        fig += f'<div class="b">{b}</div>'
    if why:
        fig += f'<div class="why">{why}</div>'
    rail, rate, last = node(kind), "", " last"
    if out:
        text, r, dim = out
        d = " dim" if dim else ""
        rail += f'<span class="dots{d}">{dots(r)}</span>'
        rate = f'<span class="rate{d}">{text}</span>'
        last = ""
    return (f'<div class="rail{last}">{rail}</div>'
            f'<div class="label {cls}{last}">{label}{rate}</div>'
            f'<div class="fig {cls}{last}">{fig}</div>')


def sep():
    return '<span class="sep">·</span>'


def panel(lang, st):
    fps = dec("23,976", lang)
    rows = []
    ms = f'{dec(st["ms"], lang)} ms'
    cost = f'{ms}{spark(float(st["ms"].replace(",", ".")), st["seed"])}'
    rows.append(stage("on", t("decode", lang), f'H.264{sep()}{t("bits", lang, st["bits"])}', st["res"],
                      out=(fps, 23.976, False)))
    rows.append(stage("flag" if st.get("gaveup") else "on", t("restore", lang),
                      f'{t("anime", lang)} {st["scale"]}', cost,
                      t("gaveup", lang) if st.get("gaveup") else None, out=(fps, 23.976, False)))
    if st["interp"]:
        rows.append(stage("on", t("interp", lang), t("camera", lang),
                          f'{t("invented", lang, st["inv"])}{sep()}{t("late", lang, st["late"])}',
                          out=("165", 165, False)))
    else:
        rows.append(stage("off", t("interp", lang), t("camera", lang), None, t("yields", lang),
                          out=(fps, 23.976, True)))
    rows.append(stage("on", t("screen", lang), f'2560×1440{sep()}165 Hz{sep()}SDR',
                      t("missed", lang, st["miss"])))
    return (f'<div class="panel" style="left:{AT[0]}px;top:{AT[1]}px">'
            f'<div class="file">{st["file"]}</div><div class="chain">{"".join(rows)}</div></div>')


S1 = dict(file="anime1080.mkv", bits=8, res="1920×1080", scale="1x", ms=N["ms1"], seed=11,
          interp=True, inv=N["inv1"], late=N["late1"], miss=N["miss1"])
S2 = dict(file="anime.mkv", bits=10, res="1280×720", scale="2x", ms=N["ms2"], seed=23,
          interp=False, miss=N["miss2"])
S3 = dict(file="anime.mkv", bits=10, res="1280×720", scale="1x", ms=N["ms3"], seed=37, gaveup=True,
          interp=True, inv=N["inv3"], late=N["late3"], miss=N["miss3"])
PAGES = [
    ("1-funcionando", "pt", S1),
    ("2-interp-desligada", "pt", S2),
    ("3-2x-desistiu", "pt", S3),
    ("4-en", "en", S1),
    ("5-zh", "zh", S1),
    ("6-ja", "ja", S1),
]

chrome = "/usr/bin/google-chrome"
profile = tempfile.mkdtemp(prefix="painel-stats-b-chrome-")  # never inside the repo
html_dir = pathlib.Path(tempfile.mkdtemp(prefix="painel-stats-b-html-"))
for name, lang, st in PAGES:
    family = f"N, {CJK.get(lang, CJK_DEFAULT)}, serif"
    vig = f'<div class="vig" style="left:{AT[0] - 96}px;top:{AT[1] - 72}px;width:1500px;height:1000px"></div>'
    html = html_dir / f"{name}.html"
    html.write_text(
        f"<!doctype html><html lang='{HTML_LANG[lang]}'><meta charset=utf-8>"
        f"<style>{CSS} body {{ font-family: {family}; }}</style><body>{vig}{panel(lang, st)}</body></html>")
    out = OUT / f"{name}.png"
    subprocess.run([chrome, "--headless=new", "--disable-gpu", "--hide-scrollbars", f"--user-data-dir={profile}",
                    "--allow-file-access-from-files", "--force-device-scale-factor=1", "--window-size=2560,1440",
                    "--virtual-time-budget=2000", f"--screenshot={out}", html.as_uri()],
                   check=True, capture_output=True)
    print(out)
