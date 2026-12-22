# Responsive player mockups: the playback screen with the control bar (barra) and the
# audio/subtitle track sheet (faixas), drawn at every window size of the responsive brief.
#
# Contract (brief-responsivo.md):
#   u = min(h/1440, w/Wref), Wref 2560 wide | 1800 medium | 1440 tall (contract v2); floors: text 14, primary text 18, time 32, icons 20, targets 32.
#   wide a >= 1.6 | medium 0.85 <= a < 1.6 | tall a < 0.85 | compact h < 720 or w < 1280
#   (Medium/Tall threshold corrected by the coordinator from 1.0 to 0.85).
#
# Usage: python3 build.py            -> writes <screen>-<w>x<h>.html
#        python3 build.py --shot     -> also captures .png and prints the geometry report
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

D = os.path.dirname(os.path.abspath(__file__))
SIZES = [(3440, 1440), (2560, 1440), (1920, 1080), (1280, 1440), (1280, 720), (1080, 1920), (640, 360)]
TOTAL = 23 * 60 + 17
CHAPTERS = [0, 90, 21 * 60 + 47]

GEAR = ('M20.51 10.96 L21.34 6.20 L26.66 6.20 L27.49 10.96 L30.75 12.31 L34.71 9.53 L38.47 13.29 L35.69 17.25 '
        'L37.04 20.51 L41.80 21.34 L41.80 26.66 L37.04 27.49 L35.69 30.75 L38.47 34.71 L34.71 38.47 L30.75 35.69 '
        'L27.49 37.04 L26.66 41.80 L21.34 41.80 L20.51 37.04 L17.25 35.69 L13.29 38.47 L9.53 34.71 L12.31 30.75 '
        'L10.96 27.49 L6.20 26.66 L6.20 21.34 L10.96 20.51 L12.31 17.25 L9.53 13.29 L13.29 9.53 L17.25 12.31Z')
ICON = {
    'prev': '<path d="M13 12v24"/><path d="M35 12 18 24l17 12z"/>',
    'play': '<path d="M16 10.5 37 24 16 37.5z"/>',
    'pause': '<path d="M18 11v26M30 11v26"/>',
    'next': '<path d="M35 12v24"/><path d="M13 12l17 12-17 12z"/>',
    'vol': '<path d="M7 19h7l10-8v26l-10-8H7z"/><path d="M30.5 18.5q4.5 5.5 0 11"/><path d="M35 13.5q9.5 10.5 0 21"/>',
    'tracks': '<rect x="6" y="11" width="36" height="26" rx="2"/><path d="M12 25h9M25 25h11M12 31h16M32 31h4"/>',
    'info': '<circle cx="24" cy="24" r="17"/><path d="M24 22v11"/><circle cx="24" cy="16" r="1.3" fill="#fff" stroke="none"/>',
    'gear': f'<path d="{GEAR}"/><circle cx="24" cy="24" r="5.5"/>',
    'exitfs': '<path d="M18 8v10H8M30 8v10h10M18 40V30H8M30 40V30h10"/>',
    'enterfs': '<path d="M8 18V8h10M30 8h10v10M8 30v10h10M40 30v10H30"/>',
}

# Track sheet content: the names of mockup 4, plus one long real-world name.
AUDIO = [('Português', 'Álamo AC3 2.0', True), ('Japonês', 'Japonês AC3 2.0', False)]
SUBS = [('Português', 'Joseph, Hakamatsu &amp; markubex · ASS', True),
        ('Português (Brasil)', 'SRT', False),
        ('Inglês', 'Dekinai · ASS', False),
        ('Sem legenda', None, False)]
SUBTITLE = 'Ninguém sabe o que existe além desta estrada, nem por que ela continua.'


def secs(t):
    m, s = t.split(':')
    return int(m) * 60 + int(s)


def classify(w, h):
    a = w / h
    if a >= 1.6:
        base = 'wide'
    elif a >= 0.85:
        base = 'medium'
    else:
        base = 'tall'
    return base, (h < 720 or w < 1280)


def r2(x):
    return round(x, 2)


class S:
    """Every size of one page, in px: design x u, held at the contract's floors."""

    def __init__(self, w, h):
        self.w, self.h = w, h
        self.base, self.compact = classify(w, h)
        self.rows = 1 if self.base == 'wide' else 2
        u = self.u = min(h / 1440, w / {'wide': 2560, 'medium': 1800, 'tall': 1440}[self.base])
        f = lambda d, lo=0.0: r2(max(d * u, lo))
        self.edge = f(96)
        # video picture: the 16:9 frame letterboxed in the window
        vw = min(w, h * 16 / 9)
        vh = vw * 9 / 16
        self.vid = dict(x=r2((w - vw) / 2), y=r2((h - vh) / 2), w=r2(vw), h=r2(vh))
        # header
        self.num, self.of, self.series, self.title = f(96, 18), f(26, 14), f(26, 14), f(44, 18)
        # control bar
        self.icon = f(44, 20)
        self.play = r2(self.icon * 60 / 44)
        self.pad = r2(max(12 * u, (32 - self.icon) / 2))
        self.ppad = r2(max(8 * u, (32 - self.play) / 2))
        self.box, self.pbox = r2(self.icon + 2 * self.pad), r2(self.play + 2 * self.ppad)
        self.g = r2(max(34 * u, 2 * self.pad))          # icon edge to icon edge
        self.bgap = r2(self.g - 2 * self.pad)           # box edge to box edge
        self.group = f(26, 8)
        self.inner = f(16, 6)
        self.label = f(26, 14)
        self.slider = f(130, 48)
        self.stroke = r2(max(3.2, 1.6 * 48 / self.icon))
        self.uline = (f(28, 12), f(3, 2), f(14, 5), f(8, 4))     # width, height, drop, inset
        # time
        self.el, self.du, self.clock = f(76, 32), f(34, 14), f(26, 14)
        # progress line and hover tip
        self.line, self.hline = f(10, 4), f(16, 6)
        self.cut = f(5, 2)
        self.tip = f(32, 14)
        self.tpad = (f(10, 4), f(16, 6), f(12, 5))
        self.trad, self.tgap, self.stem, self.stemw = f(6, 3), f(12, 4), f(20, 8), f(3, 2)
        # rows
        if self.rows == 1:
            self.ctl_c = r2(h - 90 * u)                 # centre of the icon row
            self.time_bl = r2(h - 66 * u)               # baseline of the time
        else:
            gap = f(36, 12)
            self.ctl_c = r2(h - 90 * u)
            self.r1_bl = r2(self.ctl_c - self.pbox / 2 - gap)
        # track sheet
        self.head, self.name, self.detail = f(38, 14), f(84, 18), f(34, 14)
        self.head_mb, self.entry_gap, self.detail_mt = f(46, 10), f(44, 10), f(6, 1)
        self.dot, self.dot_x = f(18, 6), f(50, 14)
        self.col, self.colgap = f(760), f(220)
        self.tabgap = r2(max(64 * u, self.head * 1.6))
        self.tdot = r2(max(self.head * 18 / 84 * 1.4, 6))      # selector dot, as the active choice's
        self.tdot_x = r2(max(self.head * 0.62, self.tdot + 6))
        # subtitle (engine: picture height / 24, margin a twelfth of the picture height)
        self.sub = r2(max(self.vid['h'] / 24, 14))
        self.sub_bl = r2(self.vid['y'] + self.vid['h'] - max(self.vid['h'] / 12, 16))
        self.sub_measure = r2(self.vid['w'] * 0.8)      # title-safe area: 80 % of the picture width
        self.sub_ol = r2(max(2 * self.vid['h'] / 1440, 1))
        # fullscreen: fullscreen on a monitor-sized window, a window otherwise
        self.fs = 'exitfs' if (w, h) in ((3440, 1440), (2560, 1440), (1920, 1080), (1080, 1920)) else 'enterfs'

    def floors(self):
        return {'text': 14, 'primary': 18, 'time': 32, 'icon': 20, 'target': 32}


def svg(name, size, stroke, cls=''):
    return (f'<svg class="ico{(" " + cls) if cls else ""}" viewBox="0 0 48 48" style="width:{size}px;height:{size}px;'
            f'stroke-width:{stroke}">{ICON[name]}</svg>')


def btn(s, name, on=False, play=False):
    size, box = (s.play, s.pbox) if play else (s.icon, s.box)
    stroke = r2(s.stroke * (3.0 / 3.2)) if play else s.stroke
    u = ''
    if on:
        uw, uh, drop, inset = s.uline
        top = r2((box + size) / 2 + drop - uh)
        u = f'<i class="uline" style="left:{r2((box - size) / 2 + inset)}px;top:{top}px;width:{uw}px;height:{uh}px"></i>'
    return f'<div class="btn" data-hit="1" style="width:{box}px;height:{box}px">{svg(name, size, stroke)}{u}</div>'


def header(s):
    return (f'<div class="ep" id="ep"><span class="num k" data-min="{s.floors()["primary"]}">18</span>'
            f'<span class="of k" data-min="14" data-drop="4">de 24</span>'
            f'<span class="stack"><span class="series k" data-min="14" data-drop="5">Bokurano</span>'
            f'<span class="title k" data-min="18">Realidade</span></span></div>')


def progress(s, t, hover, two_rows):
    p = secs(t) / TOTAL * 100
    cuts = ''.join(f'<i class="cut" style="left:{c / TOTAL * 100:.3f}%;width:{s.cut}px;margin-left:{-s.cut / 2}px"></i>'
                   for c in CHAPTERS[1:])
    hcls = ' hover' if hover else ''
    ahead = ''
    tip = ''
    if hover:
        hp = secs(hover) / TOTAL * 100
        ahead = f'<div class="ahead" style="left:{p:.3f}%;width:{hp - p:.3f}%"></div>'
        tp, tx, tb = s.tpad
        tip = (f'<div class="hov" id="hov" data-frac="{hp / 100:.5f}"><b class="k" data-min="14" data-grp="hov" '
               f'style="font-size:{s.tip}px;padding:{tp}px {tx}px {tb}px;border-radius:{s.trad}px;margin-bottom:{s.tgap}px">'
               f'{hover} <em>· Episódio</em></b><i class="stem" style="width:{s.stemw}px;height:{s.stem}px"></i></div>')
    hgt = s.hline if hover else s.line
    style = f'height:{hgt}px' if not two_rows else f'height:{hgt}px'
    return (f'<div class="prog k{hcls}" id="prog" data-grp="prog" style="{style}"><div class="played" style="width:{p:.3f}%"></div>'
            f'{ahead}{cuts}</div>{tip}')


def seq(s, items):
    """A row laid out with today's advances (layout.rs): each item carries the design gap that
    separates its visible edge from the previous item's. Targets are padded around the icon, so the
    padding is taken out of the margin and never changes the spacing."""
    out, prev_inset = [], 0.0
    for i, (html, inset, gap, lo, drop) in enumerate(items):
        g = max(gap * s.u, lo, prev_inset + inset) if i else 0.0
        ml = r2(g - prev_inset - inset) if i else 0.0
        d = f' data-drop="{drop}"' if drop else ''
        out.append(f'<div class="cell"{d} style="margin-left:{ml}px">{html}</div>')
        prev_inset = inset
    return ''.join(out)


def bar(s, t, clock, hover, on=None):
    B = lambda name, on_=False: (btn(s, name, on_), s.pad)
    lab = lambda cls, text: f'<span class="lab k {cls}" data-min="14">{text}</span>'
    slider = (f'<div class="slider k" style="width:{s.slider}px;height:{r2(max(4 * s.u, 3))}px">'
              f'<i style="width:65%"></i></div>')
    transport = [(*B('prev'), 0, 0, None), (btn(s, 'pause', play=True), s.ppad, 34, 12, None),
                 (*B('next'), 34, 12, None), (*B('vol'), 94, 24, None)]
    volume = [(slider, 0.0, 16, 6, None)] + ([(lab('volnum', '65'), 0.0, 16, 6, 2)] if s.rows == 1 else [])
    tracks = [(*B('tracks', on == 'tracks'), 94, 24, None),
              (lab('tracklab', 'Português · Português'), 0.0, 16, 6, 3),
              (*B('info', on == 'info'), 34, 12, None), (*B('gear', on == 'gear'), 34, 12, None),
              (*B(s.fs), 34, 12, None)]
    top = r2(s.ctl_c - s.pbox / 2)
    if s.rows == 1:
        ctl = (f'<div class="ctl row" id="left" style="left:{r2(s.edge - 6 * s.u - s.pad)}px;top:{top}px;'
               f'height:{s.pbox}px">' + seq(s, transport + volume + tracks) + '</div>')
        c = f'<span class="clock k" data-min="14" data-drop="1" style="font-size:{s.clock}px;margin-right:{r2(max(22 * s.u, 4))}px">{clock}</span>' if clock else ''
        tm = (f'<div class="time" id="right" data-bl="{s.time_bl}" style="right:{s.edge}px;gap:{r2(max(16 * s.u, 6))}px">{c}'
              f'<span class="el k" data-min="32" style="font-size:{s.el}px">{t}</span>'
              f'<span class="du k" data-min="14" style="font-size:{s.du}px">/ 23:17</span></div>')
        return ctl + tm + progress(s, t, hover, False)
    tracks[0] = (tracks[0][0], tracks[0][1], 0, 0, None)
    left = (f'<div class="ctl row" id="left" style="left:{r2(s.edge - s.pad)}px;top:{top}px;'
            f'height:{s.pbox}px">' + seq(s, transport + volume) + '</div>')
    right = (f'<div class="ctl row" id="right" style="right:{r2(s.edge - s.pad)}px;top:{top}px;'
             f'height:{s.pbox}px">' + seq(s, tracks) + '</div>')
    r1 = (f'<span class="el k" id="r1el" data-min="32" data-bl="{s.r1_bl}" style="left:{s.edge}px;font-size:{s.el}px">{t}</span>'
          f'<span class="du k" id="r1du" data-min="14" data-bl="{s.r1_bl}" style="right:{s.edge}px;font-size:{s.du}px">23:17</span>')
    return left + right + r1 + progress(s, t, hover, True)


def item(s, name, detail, act):
    dot = ''
    if act:
        dot = (f'<i class="dot" style="width:{s.dot}px;height:{s.dot}px;left:{-s.dot_x}px;'
               f'top:{r2(s.name * 0.452 + (s.name * 1.02 - s.name) / 2)}px"></i>')
    d = (f'<span class="d k" data-min="14" style="font-size:{s.detail}px;margin-top:{s.detail_mt}px">{detail}</span>'
         if detail else '')
    return (f'<div class="it{" act" if act else ""}" style="margin-bottom:{s.entry_gap}px">{dot}'
            f'<span class="n k" data-min="18" style="font-size:{s.name}px">{name}</span>{d}</div>')


def sheet(s):
    one = s.base == 'tall' or s.compact
    if not one:
        span = 2 * s.col + s.colgap
        kx = min(1.0, (s.w - 2 * 70 * s.u) / span)
        pad = ''
        if kx < 1:   # tight: keep the active dot inside the header's edge as well
            kx = (s.w - 2 * s.edge - s.dot_x) / span
            pad = f';padding-left:{s.dot_x}px'
        col, gap = r2(s.col * kx), r2(s.colgap * kx)
        cols = ''
        for head, items in (('Áudio', AUDIO), ('Legenda', SUBS)):
            cols += (f'<div class="col" style="width:{col}px"><h2 class="k" data-min="14" '
                     f'style="font-size:{s.head}px;margin-bottom:{s.head_mb}px">{head}</h2>'
                     + ''.join(item(s, *i) for i in items) + '</div>')
        return f'<div class="sheet two" id="sheet" style="gap:{gap}px{pad}">{cols}</div>'
    left = r2(s.edge + s.dot_x)
    width = r2(s.w - left - s.edge)
    tabs = (f'<div class="tabs" style="gap:{s.tabgap}px;margin-bottom:{s.head_mb}px">'
            f'<span class="tab k" data-min="14" style="font-size:{s.head}px">Áudio</span>'
            f'<span class="tab on k" data-min="14" style="font-size:{s.head}px">'
            f'<i class="dot" style="width:{s.tdot}px;height:{s.tdot}px;left:{-s.tdot_x}px;top:{r2(s.head * 0.56 - s.tdot / 2)}px"></i>'
            f'Legenda</span></div>')
    return (f'<div class="sheet one" id="sheet" style="left:{left}px;width:{width}px">{tabs}<div class="col">'
            + ''.join(item(s, *i) for i in SUBS) + '</div></div>')


def subtitle(s):
    return (f'<div class="sub" id="sub" data-size="{s.sub}" data-bl="{s.sub_bl}" '
            f'style="left:{s.vid["x"]}px;width:{s.vid["w"]}px">'
            f'<span class="look k" data-min="14" style="max-width:{s.sub_measure}px">{SUBTITLE}</span></div>')


def vignettes(s):
    u = s.u
    return (f'<div class="vig floor" style="height:{r2(140 * u)}px"></div>'
            f'<div class="vig tl" style="width:{r2(1200 * u)}px;height:{r2(420 * u)}px"></div>'
            f'<div class="vig bl" style="width:{r2(1900 * u)}px;height:{r2(400 * u)}px"></div>'
            f'<div class="vig br" style="width:{r2(1100 * u)}px;height:{r2(400 * u)}px"></div>')


CSS = '''
@font-face{font-family:"Newsreader";src:url(../../../../../../../crates/rpv/assets/fonts/Newsreader-VF.ttf) format("truetype");font-weight:200 800;font-style:normal;font-display:block}
@font-face{font-family:"Newsreader";src:url(../../../../../../../crates/rpv/assets/fonts/Newsreader-Italic-VF.ttf) format("truetype");font-weight:200 800;font-style:italic;font-display:block}
@font-face{font-family:"rpv-sub";src:local("Noto Sans Regular"),local("NotoSans-Regular"),url(/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf);font-weight:100 900;font-display:block}
:root{--w:#fff;--dim:rgba(255,255,255,.84);--soft:rgba(255,255,255,.72);--faint:rgba(255,255,255,.48);--track:rgba(255,255,255,.30)}
*{box-sizing:border-box;margin:0;padding:0}
html,body{overflow:hidden;background:#000}
body{position:relative;font-family:"Newsreader",serif;font-optical-sizing:auto;font-variant-numeric:lining-nums tabular-nums;color:var(--w);-webkit-font-smoothing:antialiased}
.vid{position:absolute;object-fit:cover;display:block}
.vig{position:absolute;pointer-events:none}
.vig.tl{left:0;top:0;background:linear-gradient(180deg,rgba(0,0,0,.72) 0%,rgba(0,0,0,.38) 45%,rgba(0,0,0,0) 100%);-webkit-mask-image:linear-gradient(90deg,#000 0%,rgba(0,0,0,.75) 40%,transparent 100%)}
.vig.bl{left:0;bottom:0;background:linear-gradient(0deg,rgba(0,0,0,.76) 0%,rgba(0,0,0,.40) 45%,rgba(0,0,0,0) 100%);-webkit-mask-image:linear-gradient(90deg,#000 0%,rgba(0,0,0,.8) 50%,transparent 100%)}
.vig.br{right:0;bottom:0;background:linear-gradient(0deg,rgba(0,0,0,.74) 0%,rgba(0,0,0,.40) 45%,rgba(0,0,0,0) 100%);-webkit-mask-image:linear-gradient(270deg,#000 0%,rgba(0,0,0,.75) 40%,transparent 100%)}
.vig.floor{left:0;right:0;bottom:0;background:linear-gradient(0deg,rgba(0,0,0,.52),rgba(0,0,0,0))}
.dim{position:absolute;inset:0;background:rgba(6,6,9,.55)}
.ep{position:absolute;display:flex;align-items:last baseline}
.ep .num{line-height:1;font-weight:360;letter-spacing:-.02em;font-variation-settings:"opsz" 72;white-space:nowrap}
.ep .of{color:var(--soft);white-space:nowrap}
.ep .stack{display:flex;flex-direction:column;min-width:0}
.ep .series{font-style:italic;font-weight:500;line-height:1.25}
.ep .title{font-weight:400;line-height:1.05;font-variation-settings:"opsz" 72}
.row{position:absolute;display:flex;align-items:center}
.grp,.cell{display:flex;align-items:center;flex:none}
.btn{position:relative;display:flex;align-items:center;justify-content:center;flex:none}
.ico{display:block;fill:none;stroke:var(--w);stroke-linecap:round;stroke-linejoin:round;flex:none}
.uline{position:absolute;display:block;background:var(--w)}
.slider{position:relative;background:var(--track);flex:none}
.slider i{position:absolute;left:0;top:0;bottom:0;background:var(--w)}
.lab{color:var(--soft);white-space:nowrap;line-height:1}
.time{position:absolute;display:flex;align-items:baseline}
.clock{color:var(--soft);white-space:nowrap;line-height:1}
.el{font-weight:380;line-height:1;font-variation-settings:"opsz" 72;white-space:nowrap}
.du{font-weight:450;color:var(--dim);white-space:nowrap;line-height:1}
#r1el,#r1du{position:absolute}
.prog{position:absolute;left:0;right:0;bottom:0;background:linear-gradient(rgba(255,255,255,.34),rgba(255,255,255,.34)),rgba(0,0,0,.45)}
.prog .played{position:absolute;left:0;top:0;bottom:0;background:var(--w)}
.prog .ahead{position:absolute;top:0;bottom:0;background:rgba(255,255,255,.62)}
.prog .cut{position:absolute;top:0;bottom:0;background:rgba(0,0,0,.9)}
.hov{position:absolute;display:flex;flex-direction:column;align-items:center;transform:translateX(-50%)}
.hov b{font-weight:450;line-height:1;background:rgba(0,0,0,.74);white-space:nowrap}
.hov b em{font-style:italic;color:var(--dim);font-weight:400}
.hov .stem{display:block;background:var(--w)}
.sheet{position:absolute}
.sheet.two{left:0;right:0;top:50%;transform:translateY(-54%);display:flex;justify-content:center}
.col h2{font-style:italic;font-weight:400;color:var(--dim);padding-left:2px;line-height:1}
.it{position:relative;color:var(--faint)}
.it .n{display:block;line-height:1.02;font-weight:350;font-variation-settings:"opsz" 72;overflow-wrap:break-word}
.it .d{display:block;line-height:1.3}
.it.act{color:var(--w)}
.it.act .d{color:var(--dim)}
.it .dot{position:absolute;border-radius:50%;background:var(--w)}
.it:last-child{margin-bottom:0!important}
.tabs{display:flex;align-items:baseline}
.tab{position:relative;font-style:italic;font-weight:400;color:var(--faint);line-height:1}
.tab.on{color:var(--w)}
.tab .dot{position:absolute;border-radius:50%;background:var(--w)}
.sub{position:absolute;display:flex;justify-content:center;text-align:center}
.look{display:inline-block;font-family:"rpv-sub",sans-serif;font-synthesis:none;font-weight:400;color:#fff;text-wrap:balance}
.blm{display:inline-block;width:0;height:0;vertical-align:baseline}
'''

JS = r'''
const P = __PARAMS__;
function bl(el){const m=document.createElement('i');m.className='blm';el.appendChild(m);const y=m.getBoundingClientRect().top;m.remove();return y;}
function toBaseline(el,y){el.style.top='0px';el.style.top=(y-bl(el))+'px';}
function R(el){return el.getBoundingClientRect();}
function vis(el){return el.offsetParent!==null||getComputedStyle(el).position==='fixed';}
const dropped=[];
function layout(){
  const W=P.w,H=P.h;
  // header
  const ep=document.getElementById('ep');
  ep.style.left=P.edge+'px';ep.style.top=P.hdr_top+'px';
  // time baselines
  document.querySelectorAll('[data-bl]').forEach(e=>{if(e.id!=='sub')toBaseline(e,parseFloat(e.dataset.bl));});
  // drops (compact only), in the contract's order
  const L=document.getElementById('left'),Rt=document.getElementById('right');
  function fits(){
    let ok=R(L).right+P.g<=R(Rt).left+0.5;
    const t=ep.querySelector('.title');
    ok=ok&&R(ep).right<=W-P.edge+0.5&&Math.round(R(t).height/(P.title*1.05))<=2;
    return ok;}
  function relayTime(){document.querySelectorAll('.time[data-bl]').forEach(e=>toBaseline(e,parseFloat(e.dataset.bl)));}
  if(P.compact){
    for(let k=1;k<=5&&!fits();k++){
      document.querySelectorAll('[data-drop="'+k+'"]').forEach(e=>{e.style.display='none';dropped.push(e.textContent.trim());});
      relayTime();
    }
  }
  // progress line
  const prog=document.getElementById('prog');
  if(P.rows===2){
    const el=document.getElementById('r1el'),du=document.getElementById('r1du');
    const a=R(el).right+P.g, b=R(du).left-P.g;
    const cy=P.r1_bl-0.35*P.el;
    prog.style.left=a+'px';prog.style.right=(W-b)+'px';prog.style.bottom='auto';
    prog.style.top=(cy-R(prog).height/2)+'px';
  }
  // hover tip: anchored on the line; lifted over the row if it would touch a control
  const hov=document.getElementById('hov');
  if(hov){
    const pr=R(prog);
    hov.style.left=(pr.left+pr.width*parseFloat(hov.dataset.frac))+'px';
    hov.style.top='0px';
    hov.style.top=(pr.top-R(hov).height)+'px';
    const ctrls=[...document.querySelectorAll('.row .k,.row .ico,.row [data-hit],.time .k,#r1el,#r1du')].filter(vis);
    const b=hov.querySelector('b'),stem=hov.querySelector('.stem');
    const hit=()=>ctrls.some(c=>{const r=R(c),q=R(b);return q.left<r.right&&q.right>r.left&&q.top<r.bottom&&q.bottom>r.top;});
    if(hit()){
      const top=Math.min(...ctrls.filter(c=>{const r=R(c),q=R(b);return q.left<r.right+P.g&&q.right>r.left-P.g;}).map(c=>R(c).top));
      const need=R(b).bottom-(top-P.tgap);
      stem.style.height=(parseFloat(stem.style.height)+need)+'px';
      hov.style.top=(pr.top-R(hov).height)+'px';
      P.notes.push('tip lifted over the bar row by '+need.toFixed(1)+' px');
    }
  }
  // the one-column sheet sits centred between the header and the bar
  const sh=document.getElementById('sheet');
  if(sh&&sh.classList.contains('one')){
    const top=R(ep).bottom, bot=Math.min(...[...document.querySelectorAll('.row,#r1el,#r1du,.time')].map(e=>R(e).top));
    sh.style.top='0px';
    const hh=R(sh).height;
    sh.style.top=(top+(bot-top-hh)/2)+'px';
  }
  // subtitle: wrap to at most two lines, then shrink; lift over a visible bar with a 16 px gap
  const sub=document.getElementById('sub');
  if(sub){
    const sp=sub.querySelector('.look');
    let fs=parseFloat(sub.dataset.size);
    const set=()=>{sp.style.fontSize=fs+'px';sp.style.lineHeight=(fs*1.4)+'px';
      const o=P.sub_ol,sh=[];for(const [dx,dy] of [[1,0],[-1,0],[0,1],[0,-1],[.7,.7],[-.7,.7],[.7,-.7],[-.7,-.7]])sh.push((dx*o).toFixed(2)+'px '+(dy*o).toFixed(2)+'px 0 #000');
      sp.style.textShadow=sh.join(',')+',0 '+(fs/15).toFixed(1)+'px '+(fs/5).toFixed(1)+'px rgba(0,0,0,.55)';};
    set();
    const lines=()=>Math.round(R(sp).height/(fs*1.4));
    while(lines()>2&&fs>14){fs-=0.5;set();}
    P.sub_lines=lines();P.sub_px=fs;
    // natural place: the last baseline at the engine's margin over the picture's foot
    sub.style.top='0px';
    sub.style.top=(parseFloat(sub.dataset.bl)-bl(sp))+'px';
    const bar=[...document.querySelectorAll('.row .k,.row .ico,.time .k,#r1el,#r1du,#prog,.hov b,.hov .stem')].filter(vis);
    const barTop=Math.min(...bar.map(e=>R(e).top));
    const over=R(sp).bottom-(barTop-16-P.sub_ol);
    if(over>0){sub.style.top=(parseFloat(sub.style.top)-over)+'px';P.notes.push('subtitle lifted '+over.toFixed(1)+' px');}
    P.sub_gap=barTop-R(sp).bottom;
  }
}
function report(){
  const W=P.w,H=P.h,out={size:W+'x'+H,base:P.base,compact:P.compact,u:P.u,dropped,notes:P.notes,errors:[]};
  const ks=[...document.querySelectorAll('.k')].filter(vis);
  const rect=e=>{const r=R(e);return {l:r.left,t:r.top,r:r.right,b:r.bottom};};
  for(const e of ks){const r=rect(e);
    if(r.l<-0.5||r.t<-0.5||r.r>W+0.5||r.b>H+0.5)out.errors.push('outside: '+e.className+' "'+e.textContent.trim().slice(0,30)+'" '+JSON.stringify(r));
    const min=parseFloat(e.dataset.min||0),fs=parseFloat(getComputedStyle(e).fontSize);
    if(min&&fs<min-0.01)out.errors.push('font '+fs+' < '+min+': '+e.textContent.trim().slice(0,30));}
  const icons=[...document.querySelectorAll('.ico')].filter(vis);
  for(const i of icons){const r=R(i);if(r.width<19.99)out.errors.push('icon '+r.width);
    if(r.right>W+.5||r.left<-.5||r.bottom>H+.5)out.errors.push('icon outside');}
  for(const b of document.querySelectorAll('[data-hit]')){if(!vis(b))continue;const r=R(b);if(r.width<31.99||r.height<31.99)out.errors.push('target '+r.width+'x'+r.height);}
  // pairwise overlap of visible items (text, icons, targets)
  const items=[...ks.filter(e=>!e.classList.contains('prog')),...[...document.querySelectorAll('[data-hit]')].filter(vis)];
  const anc=(a,b)=>a.contains(b)||b.contains(a);
  for(let i=0;i<items.length;i++)for(let j=i+1;j<items.length;j++){const a=items[i],b=items[j];if(anc(a,b))continue;
    if(a.dataset.grp&&a.dataset.grp===b.dataset.grp)continue;
    const p=rect(a),q=rect(b);
    if(p.l<q.r-0.5&&p.r>q.l+0.5&&p.t<q.b-0.5&&p.b>q.t+0.5){
      // the hover tip floats over the line on purpose; the subtitle sits on the picture, never on the bar
      out.errors.push('overlap: "'+a.textContent.trim().slice(0,24)+'" x "'+b.textContent.trim().slice(0,24)+'"');}}
  // the tip must not touch a control
  for(const hb of [document.querySelector('.hov b'),document.querySelector('.hov .stem')])
  if(hb)for(const c of items){if(hb.contains(c)||c===hb)continue;const p=rect(hb),q=rect(c);
    if(p.l<q.r&&p.r>q.l&&p.t<q.b&&p.b>q.t)out.errors.push('tip touches "'+c.textContent.trim().slice(0,20)+'"');}
  if(P.sub_gap!==undefined){out.sub={lines:P.sub_lines,px:P.sub_px,gap:+P.sub_gap.toFixed(1)};if(P.sub_gap<16)out.errors.push('subtitle gap '+P.sub_gap);}
  out.min_font=Math.min(...ks.filter(e=>!e.classList.contains('prog')&&!e.classList.contains('slider')).map(e=>parseFloat(getComputedStyle(e).fontSize)).filter(x=>x>0));
  document.body.dataset.report=JSON.stringify(out);
}
document.fonts.ready.then(()=>{layout();report();});
'''


def page(screen, w, h):
    s = S(w, h)
    v = s.vid
    frame = 'frame-655.jpg' if screen == 'barra' else 'frame-312.jpg'
    body = f'<img class="vid" src="frames/{frame}" style="left:{v["x"]}px;top:{v["y"]}px;width:{v["w"]}px;height:{v["h"]}px">'
    if screen == 'barra':
        body += vignettes(s) + subtitle(s) + header(s) + bar(s, '10:55', '11:32 · termina 11:44', '14:02')
    else:
        body += '<div class="dim"></div>' + vignettes(s) + header(s) + sheet(s) + bar(s, '05:12', None, None, on='tracks')
    params = dict(w=w, h=h, u=round(s.u, 4), base=s.base, compact=s.compact, rows=s.rows, edge=s.edge, g=s.g,
                  vid=v, hgap=r2(max(40 * s.u, 16)), hdr_top=r2(64 * s.u), el=s.el, tgap=s.tgap, sub_ol=s.sub_ol,
                  r1_bl=getattr(s, 'r1_bl', 0), title=s.title, notes=[])
    css = CSS + (f'.ep .num{{font-size:{s.num}px}}.ep .of{{font-size:{s.of}px;margin-left:{r2(max(12 * s.u, 4))}px}}'
                 f'.ep .stack{{margin-left:{r2(max(36 * s.u, 8))}px;max-width:{r2(w - 2 * s.edge - 3 * s.num)}px}}'
                 f'.ep .series{{font-size:{s.series}px}}.ep .title{{font-size:{s.title}px}}'
                 f'.lab{{font-size:{s.label}px}}html,body{{width:{w}px;height:{h}px}}')
    html = (f'<!doctype html>\n<!-- RPV responsive mockup: {screen} at {w}x{h} ({s.base}{", compact" if s.compact else ""}). '
            f'Font: Newsreader (OFL); subtitle in Noto Sans (OFL). -->\n'
            f'<html lang="pt-BR"><head><meta charset="utf-8"><title>{screen}-{w}x{h}</title>'
            f'<style>{css}</style></head><body>{body}'
            f'<script>{JS.replace("__PARAMS__", json.dumps(params))}</script></body></html>')
    name = f'{screen}-{w}x{h}'
    open(os.path.join(D, name + '.html'), 'w').write(html)
    return name


def build(only=()):
    return [(page(sc, w, h), w, h) for sc in ('barra', 'faixas') for w, h in SIZES
            if not only or f'{sc}-{w}x{h}' in only]


def chrome_run(args, prof):
    chrome = shutil.which('google-chrome') or shutil.which('google-chrome-stable')
    return subprocess.run(['nice', '-n', '19', 'timeout', '90', chrome, '--headless=new', '--disable-gpu',
                           '--hide-scrollbars', '--force-device-scale-factor=1', f'--user-data-dir={prof}',
                           '--allow-file-access-from-files', '--virtual-time-budget=5000'] + args,
                          capture_output=True, text=True)


def shoot(pages, tmp):
    from PIL import Image
    prof = tempfile.mkdtemp(prefix='rpv-resp-chrome-', dir=tmp)
    reports = []
    try:
        for name, w, h in pages:
            url = f'file://{os.path.join(D, name + ".html")}'
            png = os.path.join(D, name + '.png')
            chrome_run([f'--window-size={w},{h}', f'--screenshot={png}', url], prof)
            got = Image.open(png).size
            dom = chrome_run([f'--window-size={w},{h}', '--dump-dom', url], prof).stdout
            m = re.search(r'data-report="([^"]*)"', dom)
            rep = json.loads(m.group(1).replace('&quot;', '"').replace('&amp;', '&')) if m else {'errors': ['no report']}
            if got != (w, h):
                rep.setdefault('errors', []).append(f'png is {got}')
            reports.append((name, rep))
            print(name, json.dumps(rep, ensure_ascii=False))
    finally:
        shutil.rmtree(prof, ignore_errors=True)
    return reports


if __name__ == '__main__':
    only = [a for a in sys.argv[1:] if not a.startswith('--')]
    pages = build(only)
    if '--shot' in sys.argv:
        shoot(pages, os.environ.get('RPV_TMP') or tempfile.gettempdir())
