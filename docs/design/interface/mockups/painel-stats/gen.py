# Writes one HTML page per overlay state over the clean frame (mpv's reference frame without its
# stats), then renders each to PNG with headless Chrome; the numbers come from numbers.json.
import pathlib, subprocess, sys, tempfile
S = pathlib.Path(__file__).resolve().parent
FONTS = S.parents[4] / "crates/rpv/assets/fonts"
FRAME = S / "0-quadro-limpo.png"
CSS = f"""
@font-face {{ font-family: N; src: url('file://{FONTS}/Newsreader-VF.ttf'); font-weight: 200 800; }}
html, body {{ margin: 0; width: 2560px; height: 1440px; overflow: hidden; background: #000; }}
body {{ background: url('file://{FRAME}') 0 0 / 2560px 1440px no-repeat; }}
.s {{ position: absolute; left: 30px; top: 30px; font-family: N; font-size: 32px; line-height: 43px;
      color: #fff; font-variant-numeric: lining-nums tabular-nums; font-weight: 420;
      -webkit-text-stroke: 5px rgba(0,0,0,.9); paint-order: stroke fill;
      text-shadow: 2px 2px 3px rgba(0,0,0,.75); white-space: pre; }}
.g {{ display: grid; grid-template-columns: max-content max-content; column-gap: 22px; }}
.f {{ grid-column: 1 / 3; margin-bottom: 8px; }}
.l {{ grid-column: 1; font-weight: 700; }}
.v {{ grid-column: 2; }}
"""
def file(name):
    return f'<span class="f">{name}</span>'
def row(label, value):
    return f'<span class="l">{label}</span><span class="v">{value}</span>'
def more(value):
    return f'<span class="v">{value}</span>'
import json
N = json.load(open(S / "numbers.json"))
STATES = {
    "1-tudo-funcionando": [
        file("anime1080.mkv"),
        row("Vídeo", "H.264 8 bits · 1920×1080 · 23,976"),
        row("Tela", "2560×1440 · 165 Hz · SDR"),
        row("Interp.", "Câmera · ligada"),
        more(f"inventados {N['inv1']}/s · atrasados {N['late1']}"),
        row("Restaur.", f"anime 1x · {N['ms1']} ms · em dia"),
        row("Perdidas", f"{N['miss1']} atualizações"),
    ],
    "2-interp-desligada-pela-2x": [
        file("anime.mkv"),
        row("Vídeo", "H.264 10 bits · 1280×720 · 23,976"),
        row("Tela", "2560×1440 · 165 Hz · SDR"),
        row("Interp.", "Câmera · DESLIGADA"),
        more("motivo: restauração 2x ao lado"),
        more("inventados 0/s · atrasados 0"),
        row("Restaur.", f"anime 2x · {N['ms2']} ms · em dia"),
        row("Perdidas", f"{N['miss2']} atualizações"),
    ],
    "3-restauracao-desistiu-interp-voltou": [
        file("anime.mkv"),
        row("Vídeo", "H.264 10 bits · 1280×720 · 23,976"),
        row("Tela", "2560×1440 · 165 Hz · SDR"),
        row("Interp.", "Câmera · ligada"),
        more(f"inventados {N['inv3']}/s · atrasados {N['late3']}"),
        row("Restaur.", f"anime 1x · {N['ms3']} ms · em dia"),
        more("2x desistiu: não deu conta"),
        row("Perdidas", f"{N['miss3']} atualizações"),
    ],
}
chrome = "/usr/bin/google-chrome"
profile = tempfile.mkdtemp(prefix="painel-stats-chrome-")  # never inside the repo
for name, rows in STATES.items():
    html = S / f"{name}.html"
    html.write_text(f"<!doctype html><meta charset=utf-8><style>{CSS}</style><div class='s g'>{''.join(rows)}</div>")
    out = S / f"{name}.png"
    subprocess.run([chrome, "--headless=new", "--disable-gpu", "--hide-scrollbars", f"--user-data-dir={profile}",
                    "--allow-file-access-from-files", "--force-device-scale-factor=1", "--window-size=2560,1440",
                    "--virtual-time-budget=2000", f"--screenshot={out}", html.as_uri()],
                   check=True, capture_output=True)
    print(out)
