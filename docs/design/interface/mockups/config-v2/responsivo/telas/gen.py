# Responsive drawings of two RPV screens: the info panel (mockup 5) and the start screen
# (inicial/variant-c-inicio, as crates/rpv/src/ui/home.rs draws it today).
#
# Contract: scale u = min(h/1440, w/2560); every measure is design * u with a pixel floor
# (text 14, primary text 18, time 32, icons 20 with 32 px targets).
# Classes: Wide a >= 1.6, Medium 1.0 <= a < 1.6, Tall a < 1.0, Compact h < 720 or w < 1280.
#
# Writes <screen>-<w>x<h>.html next to this file; with --shot it also captures each page to
# .png with headless Chrome under nice 19 at the real window size, device scale 1, and
# --audit dumps every page's DOM to report text outside the window, overlaps and small text.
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
CUTS = [90, 21 * 60 + 47]

GEAR = ('M20.51 10.96 L21.34 6.20 L26.66 6.20 L27.49 10.96 L30.75 12.31 L34.71 9.53 L38.47 13.29 L35.69 17.25 '
        'L37.04 20.51 L41.80 21.34 L41.80 26.66 L37.04 27.49 L35.69 30.75 L38.47 34.71 L34.71 38.47 L30.75 35.69 '
        'L27.49 37.04 L26.66 41.80 L21.34 41.80 L20.51 37.04 L17.25 35.69 L13.29 38.47 L9.53 34.71 L12.31 30.75 '
        'L10.96 27.49 L6.20 26.66 L6.20 21.34 L10.96 20.51 L12.31 17.25 L9.53 13.29 L13.29 9.53 L17.25 12.31Z')
I = {
    'prev': '<svg viewBox="0 0 48 48"><path d="M13 12v24"/><path d="M35 12 18 24l17 12z"/></svg>',
    'play': '<svg viewBox="0 0 48 48"><path d="M16 10.5 37 24 16 37.5z"/></svg>',
    'pause': '<svg viewBox="0 0 48 48"><path d="M18 11v26M30 11v26"/></svg>',
    'next': '<svg viewBox="0 0 48 48"><path d="M35 12v24"/><path d="M13 12l17 12-17 12z"/></svg>',
    'vol': '<svg viewBox="0 0 48 48"><path d="M7 19h7l10-8v26l-10-8H7z"/><path d="M30.5 18.5q4.5 5.5 0 11"/><path d="M35 13.5q9.5 10.5 0 21"/></svg>',
    'tracks': '<svg viewBox="0 0 48 48"><rect x="6" y="11" width="36" height="26" rx="2"/><path d="M12 25h9M25 25h11M12 31h16M32 31h4"/></svg>',
    'info': '<svg viewBox="0 0 48 48"><circle cx="24" cy="24" r="17"/><path d="M24 22v11"/><circle cx="24" cy="16" r="1.3" fill="#fff" stroke="none"/></svg>',
    'gear': f'<svg viewBox="0 0 48 48"><path d="{GEAR}"/><circle cx="24" cy="24" r="5.5"/></svg>',
    'exitfs': '<svg viewBox="0 0 48 48"><path d="M18 8v10H8M30 8v10h10M18 40V30H8M30 40V30h10"/></svg>',
    'folder': '<svg viewBox="0 0 48 48"><path d="M6 35.5V12.5q0-2 2-2h10l4.5 5H40q2 0 2 2v18q0 2-2 2H8q-2 0-2-2z"/><path d="M6 21h36"/></svg>',
}

LOGO = '''<svg viewBox="52 104 742 238" preserveAspectRatio="xMinYMid meet" aria-label="rpv">
<g transform="translate(12.4 59.7) scale(0.56)">
<path d="M256 344 H416" fill="none" stroke="#fff" stroke-width="24" stroke-linecap="round" stroke-linejoin="round" stroke-opacity=".34"/>
<path d="M96 322 V174 Q96 152 118 152 H394 Q416 152 416 174 V344" fill="none" stroke="#fff" stroke-width="24" stroke-linecap="round" stroke-linejoin="round"/>
<path d="M96 322 Q96 344 118 344 H206" fill="none" stroke="#fff" stroke-width="24" stroke-linecap="round" stroke-linejoin="round"/>
<circle cx="206" cy="344" r="28" fill="#fff"/>
<path d="M228 194 L305.7 243.9 L228 293.9 Z" fill="none" stroke="#fff" stroke-width="22" stroke-linecap="round" stroke-linejoin="round"/>
</g>
<path transform="translate(315.52 268) scale(0.15000 -0.15000)" d="M676.4 1042Q718.2 1042 742.7 1018.3Q767.2 994.5 767.2 952.9Q767.2 903 736.6 872.5Q706 841.9 658.7 841.9Q637.2 841.9 616.1 847.1Q595 852.3 571.4 857.5Q547.7 862.7 517.5 862.7Q487.4 862.7 460.6 852.2Q433.7 841.8 406.6 822.5Q379.5 803.1 347.3 774.1V814.4Q423.7 892.7 476 938.6Q528.3 984.5 563.8 1006.6Q599.2 1028.7 625.4 1035.4Q651.5 1042 676.4 1042ZM360.2 855.6V53.4L523.5 24.9V0H45.9V24.9L189.6 53.4V871.3Q176.6 878.7 156.9 889.8Q137.2 900.9 109.1 917Q81 933.1 44 954.3V971.9L355.7 1055H360.2Z" fill="#fff"/>
<path transform="translate(436.57 268) scale(0.15000 -0.15000)" d="M924.9 486.8Q924.9 701.8 842.9 808.7Q760.9 915.6 601.7 915.6Q546.3 915.6 495.3 903.4Q444.3 891.1 394.7 863Q345.1 834.9 293 785.9L278.3 803.6Q347.4 873.4 405.2 919.8Q463 966.3 512.2 993.5Q561.4 1020.8 604.9 1032.4Q648.4 1044 688.5 1044Q819.4 1044 912.9 983.9Q1006.4 923.8 1056.4 815.9Q1106.5 708 1106.5 562.4Q1106.5 379.1 1036.8 248.6Q967.1 118 845 49Q722.9 -20 565 -20Q505.4 -20 444.4 -10.6Q383.5 -1.1 327.1 18.8Q270.6 38.8 222.9 69.9H348.1V-391.6L508.8 -420.1V-445H33.8V-420.1L177.5 -391.6V871.3Q164.5 878.7 144.8 889.8Q125.1 900.9 97 917Q68.9 933.1 31.9 954.3V971.9L343.6 1055H348.1V891.4V252.5Q348.1 188.4 380.7 136.7Q413.2 85.1 470.9 55.1Q528.6 25.1 602.1 25.1Q704.4 25.1 776.7 79.4Q849 133.8 886.9 237.1Q924.9 340.5 924.9 486.8Z" fill="#fff"/>
<path transform="translate(617.62 268) scale(0.15000 -0.15000)" d="M1000.5 966.4 588.7 -26H565.4L113.4 958.4L-16.3 993.9V1024H447.5V993.9L302.1 960.3L659.5 165.1L617 158.5L926.3 965.4L783.5 993.9V1024H1122.5V993.9Z" fill="#fff"/>
</svg>'''


def classes(w, h):
    """(base class, compact), contract v2: Wide a >= 1.6, Medium 0.85 <= a < 1.6, Tall below."""
    a = w / h
    base = 'wide' if a >= 1.6 else 'medium' if a >= 0.85 else 'tall'
    return base, (h < 720 or w < 1280)


class S:
    """Design units to pixels with the contract's floors."""
    TEXT, PRIMARY, TIME, ICON, TARGET = 14, 18, 32, 20, 32

    def __init__(self, w, h):
        self.w, self.h = w, h
        # v2: the width reference depends on the class
        self.u = min(h / 1440, w / {'wide': 2560, 'medium': 1800, 'tall': 1440}[classes(w, h)[0]])

    def __call__(self, d, floor=0.0):
        return max(d * self.u, floor)


def p(v):
    return f'{v:.2f}px'


HEAD = '''<!doctype html>
<!-- Fonte: Newsreader (SIL Open Font License), da pasta de fontes do player -->
<html lang="pt-BR"><head><meta charset="utf-8"><title>{title}</title>
<style>
@font-face{{font-family:"Newsreader";src:url(../../../../../../../crates/rpv/assets/fonts/Newsreader-VF.ttf) format("truetype");font-weight:200 800;font-style:normal;font-display:block}}
@font-face{{font-family:"Newsreader";src:url(../../../../../../../crates/rpv/assets/fonts/Newsreader-Italic-VF.ttf) format("truetype");font-weight:200 800;font-style:italic;font-display:block}}
:root{{--w:#fff;--dim:rgba(255,255,255,.84);--soft:rgba(255,255,255,.72);--faint:rgba(255,255,255,.48);--track:rgba(255,255,255,.30)}}
*{{box-sizing:border-box;margin:0;padding:0}}
html,body{{width:{w}px;height:{h}px;overflow:hidden}}
body{{position:relative;background:#000;font-family:"Newsreader",serif;font-optical-sizing:auto;
  font-variant-numeric:lining-nums tabular-nums;color:var(--w);-webkit-font-smoothing:antialiased}}
.abs{{position:absolute}}
svg{{display:block;fill:none;stroke:var(--w);stroke-linecap:round;stroke-linejoin:round}}
#audit{{display:none}}
{css}
</style></head>
<body>
{body}
<pre id="audit"></pre>
<script>
document.fonts.ready.then(()=>setTimeout(()=>{{
  const W=document.body.offsetWidth,H=document.body.offsetHeight,boxes=[],out=[];
  const tw=document.createTreeWalker(document.body,NodeFilter.SHOW_TEXT);let n;
  while((n=tw.nextNode())){{
    const t=n.textContent.trim(); if(!t||n.parentElement.closest('#audit,script,style'))continue;
    const el=n.parentElement; if(!el.getClientRects().length)continue;
    const fs=parseFloat(getComputedStyle(el).fontSize); if(fs<13.95)out.push('SMALL '+t+' '+fs);
    const r=document.createRange();r.selectNodeContents(n);
    for(const b of r.getClientRects())boxes.push({{k:t.slice(0,28)+' ('+fs.toFixed(1)+')',x:b.left,y:b.top,r:b.right,b:b.bottom,el}});
  }}
  document.querySelectorAll('svg:not(.mk svg)').forEach(s=>{{const b=s.getBoundingClientRect();
    if(s.getClientRects().length)boxes.push({{k:'icon '+(s.closest('[data-k]')||{{dataset:{{}}}}).dataset.k+' '+b.width.toFixed(1),x:b.left,y:b.top,r:b.right,b:b.bottom,el:s}});}});
  for(const b of boxes){{if(b.x<-0.5||b.y<-0.5||b.r>W+0.5||b.b>H+0.5)out.push('OUT '+b.k+' '+[b.x,b.y,b.r,b.b].map(v=>v.toFixed(0)));}}
  for(let i=0;i<boxes.length;i++)for(let j=i+1;j<boxes.length;j++){{const a=boxes[i],c=boxes[j];
    if(a.el===c.el)continue;
    const ox=Math.min(a.r,c.r)-Math.max(a.x,c.x),oy=Math.min(a.b,c.b)-Math.max(a.y,c.y);
    if(ox>1&&oy>1)out.push('OVL '+a.k+' | '+c.k+' '+ox.toFixed(1)+'x'+oy.toFixed(1));}}
  document.getElementById('audit').textContent=JSON.stringify({{out,n:boxes.length,W,H}});
}},50));
</script>
</body></html>'''


def page(name, w, h, css, body):
    html = HEAD.format(title=name, w=w, h=h, css=css, body=body)
    path = os.path.join(D, f'{name}.html')
    with open(path, 'w') as f:
        f.write(html)
    return path


def secs(t):
    m, s = t.split(':')
    return int(m) * 60 + int(s)


# ---------------------------------------------------------------- shared player parts

def video_rect(w, h):
    """The 16:9 picture letterboxed in the window."""
    if w / h < 16 / 9:
        vw, vh = w, w * 9 / 16
    else:
        vw, vh = h * 16 / 9, h
    return (w - vw) / 2, (h - vh) / 2, vw, vh


def corners_css(s):
    u = s
    return f'''
.vig{{position:absolute;pointer-events:none}}
.vig.tl{{left:0;top:0;width:{p(u(1200))};height:{p(u(420))};
  background:linear-gradient(180deg,rgba(0,0,0,.72) 0%,rgba(0,0,0,.38) 45%,rgba(0,0,0,0) 100%);
  -webkit-mask-image:linear-gradient(90deg,#000 0%,rgba(0,0,0,.75) 40%,transparent 100%)}}
.vig.bl{{left:0;bottom:0;width:{p(u(1900))};height:{p(u(400))};
  background:linear-gradient(0deg,rgba(0,0,0,.76) 0%,rgba(0,0,0,.40) 45%,rgba(0,0,0,0) 100%);
  -webkit-mask-image:linear-gradient(90deg,#000 0%,rgba(0,0,0,.8) 50%,transparent 100%)}}
.vig.br{{right:0;bottom:0;width:{p(u(1100))};height:{p(u(400))};
  background:linear-gradient(0deg,rgba(0,0,0,.74) 0%,rgba(0,0,0,.40) 45%,rgba(0,0,0,0) 100%);
  -webkit-mask-image:linear-gradient(270deg,#000 0%,rgba(0,0,0,.75) 40%,transparent 100%)}}
.vig.floor{{left:0;bottom:0;right:0;height:{p(u(140))};background:linear-gradient(0deg,rgba(0,0,0,.52),rgba(0,0,0,0))}}
.dim.deep{{position:absolute;inset:0;background:rgba(6,6,9,.55)}}
'''


CORNERS = '<div class="vig floor"></div><div class="vig tl"></div><div class="vig bl"></div><div class="vig br"></div>'


def header_css(s, base, band_top=None):
    """`.ep`: number, "de N", series over title. Wide/Medium: top-left of the window.
    Tall: above the video band, the title free to wrap to a second line."""
    num, of, ser, tit = s(96, S.PRIMARY), s(26, S.TEXT), s(26, S.TEXT), s(44, S.PRIMARY)
    edge = s(96)
    if base == 'tall':
        pos = f'left:{p(edge)};top:{p(s(64))};max-width:{p(s.w - 2 * edge)}'
        wrap = 'white-space:normal;max-width:' + p(s.w - 2 * edge - num * 1.6 - of * 3) + \
               ';display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden'
    else:
        pos = f'left:{p(edge)};top:{p(s(64))}'
        wrap = 'white-space:nowrap'
    return f'''
.ep{{position:absolute;{pos};display:flex;align-items:last baseline;gap:{p(s(22))}}}
.ep .num{{font-size:{p(num)};line-height:1;font-weight:360;letter-spacing:-.02em;font-variation-settings:"opsz" 72}}
.ep .of{{font-size:{p(of)};color:var(--soft);margin-left:{p(-s(10))};white-space:nowrap}}
.ep .stack{{display:flex;flex-direction:column;margin-left:{p(s(14))}}}
.ep .series{{font-size:{p(ser)};font-style:italic;font-weight:500;line-height:1.25}}
.ep .title{{font-size:{p(tit)};font-weight:400;line-height:1.05;font-variation-settings:"opsz" 72;{wrap}}}
'''


def header(drop=()):
    of = '' if 'of' in drop else '<span class="of">de 24</span>'
    series = '' if 'series' in drop else '<span class="series">Bokurano</span>'
    return (f'<div class="ep"><span class="num">18</span>{of}'
            f'<span class="stack">{series}<span class="title">Realidade</span></span></div>')


def icon_metrics(s):
    ic = s(44, S.ICON)
    play = s(60, S.ICON * 60 / 44)
    gap = max(s(34), S.TARGET - ic)
    # keep the 3.2-unit stroke at least 1.4 px wide on screen
    stroke = max(3.2, 1.4 * 48 / ic)
    return ic, play, gap, stroke


def ctl_css(s):
    ic, play, gap, stroke = icon_metrics(s)
    return f'''
.ctl svg{{width:{p(ic)};height:{p(ic)};stroke-width:{stroke:.2f}}}
.ctl .pp svg{{width:{p(play)};height:{p(play)};stroke-width:{max(3.0, 1.4 * 48 / play):.2f}}}
.ctl .grp{{display:flex;align-items:center;gap:{p(s(16, 6))}}}
.ctl .slider{{position:relative;width:{p(s(130))};height:{p(s(4, 3))};background:var(--track)}}
.ctl .slider i{{position:absolute;left:0;top:0;bottom:0;background:var(--w)}}
.ctl .lab{{font-size:{p(s(26, S.TEXT))};color:var(--soft);white-space:nowrap;line-height:1}}
.ctl .on{{position:relative}}
.ctl .on::after{{content:"";position:absolute;left:{p(ic * 8 / 44)};width:{p(ic * 28 / 44)};bottom:{p(-ic * 14 / 44)};height:{p(max(s(3), 2))};background:var(--w)}}
'''


def b(k, on, inner, cls=''):
    c = ' '.join(x for x in (cls, 'on' if on == k else '') if x)
    return f'<div data-k="{k}" class="{c}">{inner}</div>'


def cuts():
    return ''.join(f'<i class="cut" style="left:{c / TOTAL * 100:.3f}%"></i>' for c in CUTS)


def line_css(s, sel):
    return f'''
{sel}{{background:linear-gradient(rgba(255,255,255,.34),rgba(255,255,255,.34)),rgba(0,0,0,.45)}}
{sel} .played{{position:absolute;left:0;top:0;bottom:0;background:var(--w)}}
{sel} .cut{{position:absolute;top:0;bottom:0;width:{p(s(5, 2))};margin-left:{p(-s(5, 2) / 2)};background:rgba(0,0,0,.9)}}
'''


def one_row_bar(s, t, on, drop):
    """Wide: today's single row. Left the buttons, right the time, the line on the bottom edge."""
    ic, play, gap, stroke = icon_metrics(s)
    edge = s(96)
    css = ctl_css(s) + f'''
.ctl{{position:absolute;left:{p(edge - s(6))};bottom:{p(s(60))};display:flex;align-items:center;gap:{p(gap)}}}
.ctl .gap{{width:{p(s(26))}}}
.time{{position:absolute;right:{p(edge)};bottom:{p(s(60) - s(14))};display:flex;align-items:baseline;gap:{p(s(16, 5))}}}
.time .el{{font-size:{p(s(76, S.TIME))};font-weight:380;line-height:1;font-variation-settings:"opsz" 72}}
.time .du{{font-size:{p(s(34, S.TEXT))};font-weight:450;color:var(--dim);white-space:nowrap}}
.prog{{position:absolute;left:0;right:0;bottom:0;height:{p(s(10, 4))}}}
''' + line_css(s, '.prog')
    vol_n = '' if 'volnum' in drop else '<span class="lab">65</span>'
    trk = '' if 'track' in drop else '<span class="lab">Português · Português</span>'
    body = ('<div class="ctl">'
            + b('prev', on, I['prev']) + b('pp', on, I['pause'], 'pp') + b('next', on, I['next'])
            + '<div class="gap"></div>'
            + f'<div class="grp" data-k="vol">{I["vol"]}<div class="slider"><i style="width:65%"></i></div>{vol_n}</div>'
            + '<div class="gap"></div>'
            + f'<div class="grp">{b("tracks", on, I["tracks"])}{trk}</div>'
            + b('info', on, I['info']) + b('gear', on, I['gear']) + b('exitfs', on, I['exitfs']) + '</div>'
            + f'<div class="time"><span class="el">{t}</span><span class="du">/ 23:17</span></div>'
            + f'<div class="prog"><div class="played" style="width:{secs(t) / TOTAL * 100:.3f}%"></div>{cuts()}</div>')
    return css, body


def two_row_bar(s, t, on, drop, top=None):
    """Medium and Tall. Row 1: time, line, duration. Row 2: prev/play/next and the volume
    icon at the left; tracks/info/settings/fullscreen at the right. Clock and volume
    number hidden. Medium sits on the window's bottom; Tall right under the video band."""
    ic, play, gap, stroke = icon_metrics(s)
    edge = s(96)
    pos = f'top:{p(top)}' if top is not None else f'bottom:{p(s(60))}'
    css = ctl_css(s) + f'''
.bar2{{position:absolute;left:{p(edge)};right:{p(edge)};{pos}}}
.bar2 .r1{{display:flex;align-items:center;gap:{p(s(28, 12))}}}
.bar2 .el{{font-size:{p(s(76, S.TIME))};font-weight:380;line-height:1;font-variation-settings:"opsz" 72}}
.bar2 .du{{font-size:{p(s(34, S.TEXT))};font-weight:450;color:var(--dim);white-space:nowrap;line-height:1}}
.bar2 .line{{position:relative;flex:1;height:{p(s(10, 4))}}}
.bar2 .r2{{display:flex;justify-content:space-between;align-items:center;margin-top:{p(s(40, 14))}}}
.bar2 .r2 .side{{display:flex;align-items:center;gap:{p(gap)}}}
.ctl.side .gap{{width:{p(s(26))}}}
.ctl .slider.s2{{width:{p(s(130, 48))}}}
''' + line_css(s, '.bar2 .line')
    trk = '' if 'track' in drop else '<span class="lab">Português · Português</span>'
    body = ('<div class="bar2">'
            f'<div class="r1"><span class="el">{t}</span>'
            f'<div class="line"><div class="played" style="width:{secs(t) / TOTAL * 100:.3f}%"></div>{cuts()}</div>'
            '<span class="du">23:17</span></div>'
            '<div class="r2">'
            '<div class="ctl side">' + b('prev', on, I['prev']) + b('pp', on, I['pause'], 'pp') + b('next', on, I['next'])
            + '<div class="gap"></div>'
            + f'<div class="grp" data-k="vol">{I["vol"]}<div class="slider s2"><i style="width:65%"></i></div></div>' + '</div>'
            '<div class="ctl side">' + f'<div class="grp">{b("tracks", on, I["tracks"])}{trk}</div>'
            + b('info', on, I['info']) + b('gear', on, I['gear']) + b('exitfs', on, I['exitfs']) + '</div>'
            '</div></div>')
    return css, body


def bar_height(s):
    """Height of the two-row bar, to place it under the band."""
    ic, play, gap, stroke = icon_metrics(s)
    return s(76, S.TIME) + s(40, 14) + play


# ---------------------------------------------------------------- info

ROWS = [
    ('Arquivo', 'Bokurano 18 - Realidade.mkv', ['524 MB', '23:17']),
    ('Vídeo', 'H.264 High 10', ['1280×720', '23,976 quadros/s', 'decodificado no processador']),
    ('Áudio', 'AC-3 2.0', ['48 kHz']),
    ('Legenda', 'ASS', []),
    ('Tela', None, ['165 Hz', 'SDR']),
]


def detail(parts):
    if not parts:
        return ''
    # wraps between its parts, as wrap_parts does in the player
    return '<small>' + ' · '.join(f'<span class="pt">{x}</span>' for x in parts) + '</small>'


def info_css(s, mode):
    lab, val, det = s(34, S.TEXT), s(46, S.PRIMARY), s(34, S.TEXT)
    line = max(s(56), val * 56 / 46)
    pad = s(26)
    edge = s(96)
    common = f'''
.spec .pt{{white-space:nowrap}}
.spec dt{{font-size:{p(lab)};font-style:italic;color:var(--dim);line-height:{p(line)}}}
.spec dd{{font-size:{p(val)};line-height:{p(line)};font-weight:400}}
.spec dd small{{display:block;font-size:{p(det)};line-height:1.4;color:var(--dim);margin-top:{p(s(4))}}}
'''
    if mode == 'grid':
        # today's grid, scaled by u: 300 | 64 | 1100, centered, translate(-50%, -52%)
        return common + f'''
.spec{{position:absolute;left:50%;top:50%;transform:translate(-50%,-52%);display:grid;
  grid-template-columns:{p(s(300))} {p(s(1100))};column-gap:{p(s(64))}}}
.spec dt,.spec dd{{padding:{p(pad)} 0;border-top:1px solid rgba(255,255,255,.16)}}
.spec dt{{text-align:right}}
.spec .first{{border-top:0}}
'''
    if mode == 'column':
        # Tall: one full-width column, the label above its value
        return common + f'''
.spec{{position:absolute;left:{p(edge)};right:{p(edge)};top:50%;transform:translateY(-50%)}}
.spec .row{{padding:{p(pad)} 0;border-top:1px solid rgba(255,255,255,.16)}}
.spec .row.first{{border-top:0}}
.spec dt{{line-height:1.4;margin-bottom:{p(s(6, 2))}}}
'''
    # compact: one section at a time; the section names on one line, the open one white,
    # its value under them
    return common + f'''
.spec{{position:absolute;left:{p(edge)};right:{p(edge)};top:50%;transform:translateY(-50%)}}
.spec .names{{display:flex;flex-wrap:nowrap;white-space:nowrap;align-items:baseline;column-gap:{p(lab * 34 / 32)};margin-bottom:{p(s(52, 14))}}}
.spec .names dt{{color:var(--faint);line-height:1.4}}
.spec .names dt.act{{color:var(--w)}}
.spec .names dt.act::before{{content:"";display:inline-block;border-radius:50%;background:currentColor;
  width:{p(lab * 11 / 32)};height:{p(lab * 11 / 32)};margin-right:{p(lab * 11 / 32 + 2)};vertical-align:.06em}}
'''


def screen_of(w, h):
    """The display the window is on: full screen on 3440, 1920x1080 and the portrait one;
    the others are windows on the 2560x1440 monitor of mockup 5."""
    return f'{w}×{h}' if (w, h) in ((3440, 1440), (1920, 1080), (1080, 1920)) else '2560×1440'


def info_body(mode, screen):
    if mode == 'grid':
        out = '<dl class="spec">'
        for i, (k, v, d) in enumerate(ROWS):
            f = ' class="first"' if i == 0 else ''
            out += f'<dt{f}>{k}</dt><dd{f}>{v or screen}{detail(d)}</dd>'
        return out + '</dl>'
    if mode == 'column':
        out = '<dl class="spec">'
        for i, (k, v, d) in enumerate(ROWS):
            f = ' first' if i == 0 else ''
            out += f'<div class="row{f}"><dt>{k}</dt><dd>{v or screen}{detail(d)}</dd></div>'
        return out + '</dl>'
    k, v, d = ROWS[0]
    names = ''.join(f'<dt class="{"act" if i == 0 else ""}">{r[0]}</dt>' for i, r in enumerate(ROWS))
    return f'<dl class="spec"><div class="names">{names}</div><dd>{v}{detail(d)}</dd></dl>'


def info_page(w, h):
    s = S(w, h)
    base, compact = classes(w, h)
    vx, vy, vw, vh = video_rect(w, h)
    css = corners_css(s) + f'''
.video{{position:absolute;left:{p(vx)};top:{p(vy)};width:{p(vw)};height:{p(vh)};background:url(img/frame-1004.jpg) center/cover no-repeat}}
'''
    drop = []
    if base == 'wide':
        if compact:
            drop = ['volnum', 'track']
        bcss, bbody = one_row_bar(s, '16:44', 'info', drop)
    elif base == 'medium':
        bcss, bbody = two_row_bar(s, '16:44', 'info', drop)
    else:
        bcss, bbody = two_row_bar(s, '16:44', 'info', drop)
    mode = 'grid' if base in ('wide', 'medium') else 'column'
    if compact or base == 'tall':
        mode = 'one'
    css += header_css(s, base, vy) + bcss + info_css(s, mode)
    body = ('<div class="video"></div><div class="dim deep"></div>' + CORNERS + header() + info_body(mode, screen_of(w, h)) + bbody)
    return page(f'info-{w}x{h}', w, h, css, body), dict(base=base, compact=compact, drop=drop, mode=mode, u=s.u)


# ---------------------------------------------------------------- home

RECENTS = [  # newest first: the picture behind, then the cards (ui/mod.rs fixtures)
    dict(n='18', serie='Bokurano', title='Realidade', total=24, pos=64.39, dur=1397.0, img='variant-c-bokurano-18.jpg'),
    dict(n='01', serie='Ao Ashi', pos=120.78, dur=1468.0, img='variant-c-ao-ashi-01.jpg'),
    dict(n='03', serie='Black Clover', pos=297.0, dur=1421.0, img='variant-c-black-clover-03.jpg'),
]


def mmss(t):
    t = int(t)
    return f'{t // 60:02d}:{t % 60:02d}'


def home_page(w, h):
    s = S(w, h)
    base, compact = classes(w, h)
    edge = s(96)
    # the recent files as a list (picture, caption beside it): Tall, and the floor case where
    # 288-unit cards cannot hold their captions at the 18 px floor
    listed = base == 'tall' or (compact and s(288) < 120)
    stacked = base != 'wide'  # Medium too: today's row overlaps the hero at 1280x1440 (contract gap)
    hero, *others = RECENTS
    num, of, ser, tit = s(236, S.PRIMARY), s(40, S.TEXT), s(46, S.TEXT), s(124, S.PRIMARY)
    play = s(76, S.ICON)
    el, du = s(60, S.TIME), s(32, S.TEXT)
    cn, cs = s(34, S.PRIMARY), s(28, S.PRIMARY)
    key_f = s(26, S.TEXT)
    key_side = max(s(40), key_f * 40 / 26)
    card_w, card_h = s(288), s(162)
    shade_bottom = s(860) if not stacked else min(h, s(860) + 0.5 * w)
    css = f'''
.bg{{position:absolute;inset:0;background:url(img/{hero["img"]}) center/cover no-repeat}}
.shade{{position:absolute;pointer-events:none}}
.shade.all{{inset:0;background:rgba(4,5,8,.16)}}
.shade.bottom{{left:0;right:0;bottom:0;height:{p(shade_bottom)};
  background:linear-gradient(0deg,rgba(0,0,0,.92) 0%,rgba(0,0,0,.70) 30%,rgba(0,0,0,.28) 64%,rgba(0,0,0,0) 100%)}}
.shade.left{{left:0;top:0;bottom:0;width:{p(s(1560))};
  background:linear-gradient(90deg,rgba(0,0,0,.66) 0%,rgba(0,0,0,.34) 46%,rgba(0,0,0,0) 100%)}}
.shade.top{{left:0;right:0;top:0;height:{p(s(280))};background:linear-gradient(180deg,rgba(0,0,0,.50),rgba(0,0,0,0))}}
.mk{{position:absolute;left:{p(edge - s(8))};top:{p(s(58))};width:{p(s(200))};height:{p(s(66))};opacity:.84}}
.mk svg{{width:100%;height:100%}}
.hero .head{{display:flex;align-items:last baseline}}
.hero .num{{font-size:{p(num)};line-height:.78;font-weight:330;letter-spacing:-.035em;font-variation-settings:"opsz" 72}}
.hero .of{{font-size:{p(of)};color:var(--soft);margin-left:{p(s(14))};white-space:nowrap}}
.hero .stack{{display:flex;flex-direction:column;margin-left:{p(s(52))}}}
.hero .series{{font-size:{p(ser)};font-style:italic;font-weight:500;line-height:1.15;margin-bottom:{p(s(6))};white-space:nowrap}}
.hero .title{{font-size:{p(tit)};font-weight:370;line-height:.9;letter-spacing:-.012em;font-variation-settings:"opsz" 72;white-space:nowrap}}
.hero .go{{display:flex;align-items:center;gap:{p(s(30, 8))};margin-top:{p(s(70))}}}
.hero .go svg{{width:{p(play)};height:{p(play)};stroke-width:{max(3.0, 1.4 * 48 / play):.2f};margin-left:{p(-s(10))}}}
.hero .fio{{position:relative;width:{p(s(600))};height:{p(s(5, 3))};
  background:linear-gradient(rgba(255,255,255,.30),rgba(255,255,255,.30)),rgba(0,0,0,.4)}}
.hero .fio i{{position:absolute;left:0;top:0;bottom:0;background:var(--w)}}
.hero .t{{display:flex;align-items:baseline;gap:{p(s(12, 4))};margin-left:{p(s(6))}}}
.hero .t .el{{font-size:{p(el)};font-weight:380;line-height:1;font-variation-settings:"opsz" 72}}
.hero .t .du{{font-size:{p(du)};font-weight:450;color:var(--dim);white-space:nowrap}}
.card .pic{{position:relative;width:{p(card_w)};height:{p(card_h)};border-radius:{p(s(4, 2))};overflow:hidden;background:#000 center/cover no-repeat}}
.card .pic::after{{content:"";position:absolute;inset:0;background:rgba(0,0,0,.36)}}
.card .rail{{position:absolute;left:0;right:0;bottom:0;height:{p(s(5, 3))};z-index:1;
  background:linear-gradient(rgba(255,255,255,.34),rgba(255,255,255,.34)),rgba(0,0,0,.55)}}
.card .rail i{{position:absolute;left:0;top:0;bottom:0;background:var(--w)}}
.card .cap{{display:flex;align-items:baseline;gap:{p(s(14, 6))};white-space:nowrap}}
.card .cap .n{{font-size:{p(cn)};font-weight:400;line-height:1}}
.card .cap .s{{font-size:{p(cs)};font-style:italic;color:var(--dim);line-height:1}}
.card.open .pic{{display:flex;align-items:center;justify-content:center;background:rgba(255,255,255,.07)}}
.card.open .pic::after{{display:none}}
.card.open svg{{width:{p(s(60, S.ICON))};height:{p(s(60, S.ICON))};stroke:var(--dim);stroke-width:{max(3.0, 1.4 * 48 / s(60, S.ICON)):.2f}}}
.card.open .cap .s{{font-style:normal;color:var(--dim)}}
.key{{display:inline-flex;align-items:center;justify-content:center;min-width:{p(key_side)};height:{p(key_side)};padding:0 {p(s(10, 4))};
  border-radius:{p(s(6, 3))};background:rgba(255,255,255,.14);font-size:{p(key_f)};line-height:1;color:var(--w);font-style:normal}}
'''
    if stacked:
        # one column at the bottom-left: the hero, then the files
        css += f'''
.col{{position:absolute;left:{p(edge)};right:{p(edge)};bottom:{p(s(60) + s(15))}}}
.col .recent{{margin-top:{p(s(110, 24))}}}
'''
    if not listed:
        # today's row of cards: bottom-right beside the hero in Wide, under it in Medium
        css += f'''
.hero{{position:absolute;left:{p(edge)};bottom:{p(s(60))}}}
.recent{{position:absolute;right:{p(edge)};bottom:{p(s(60) + s(15))};display:flex;gap:{p(s(36))};align-items:flex-end}}
.card{{width:{p(card_w)}}}
.card .cap{{margin-top:{p(s(20))}}}
.card.open .cap{{margin-bottom:{p(-s(5))}}}
.key{{transform:translateY({p(-s(4))})}}
'''
    else:
        css += f'''
.recent{{display:flex;flex-direction:column;gap:{p(s(36, 8))}}}
.card{{display:flex;align-items:center;gap:{p(s(28, 8))}}}
.card .pic{{flex:none}}
'''
        if not stacked:
            css += f'''
.hero{{position:absolute;left:{p(edge)};bottom:{p(s(60))}}}
.recent{{position:absolute;right:{p(edge)};bottom:{p(s(60) + s(15))}}}
'''
    pct = hero['pos'] / hero['dur'] * 100
    hero_html = ('<div class="hero"><div class="head">'
                 f'<span class="num">{hero["n"]}</span><span class="of">de {hero["total"]}</span>'
                 f'<span class="stack"><span class="series">{hero["serie"]}</span><span class="title">{hero["title"]}</span></span></div>'
                 f'<div class="go" data-k="play">{I["play"]}<div class="fio"><i style="width:{pct:.3f}%"></i></div>'
                 f'<div class="t"><span class="el">{mmss(hero["pos"])}</span><span class="du">/ {mmss(hero["dur"])}</span></div></div></div>')
    cards = ''
    for r in others:
        cards += (f'<div class="card"><div class="pic" style="background-image:url(img/{r["img"]})">'
                  f'<div class="rail"><i style="width:{r["pos"] / r["dur"] * 100:.3f}%"></i></div></div>'
                  f'<div class="cap"><span class="n">{r["n"]}</span><span class="s">{r["serie"]}</span></div></div>')
    cards += (f'<div class="card open"><div class="pic" data-k="folder">{I["folder"]}</div>'
              '<div class="cap"><span class="s">Abrir</span><span class="key">O</span></div></div>')
    recent = f'<div class="recent">{cards}</div>'
    shades = '<div class="shade all"></div><div class="shade top"></div><div class="shade left"></div><div class="shade bottom"></div>'
    if stacked:
        css += '.col .hero,.col .recent{position:static}\n.col .recent{width:max-content}\n'
    content = f'<div class="col">{hero_html}{recent}</div>' if stacked else hero_html + recent
    body = '<div class="bg"></div>' + shades + f'<div class="mk">{LOGO}</div>' + content
    return page(f'home-{w}x{h}', w, h, css, body), dict(base=base, compact=compact, listed=listed, stacked=stacked, u=s.u)


# ---------------------------------------------------------------- capture

def chrome():
    return shutil.which('google-chrome') or shutil.which('google-chrome-stable')


def run_chrome(args, w, h, prof):
    return subprocess.run(['nice', '-n', '19', 'timeout', '90', chrome(), '--headless=new', '--disable-gpu',
                           '--hide-scrollbars', '--force-device-scale-factor=1', f'--user-data-dir={prof}',
                           f'--window-size={w},{h}', '--virtual-time-budget=5000', *args],
                          capture_output=True, text=True)


def main():
    pages = []
    for w, h in SIZES:
        path, meta = info_page(w, h)
        pages.append((path, w, h, meta))
        path, meta = home_page(w, h)
        pages.append((path, w, h, meta))
    shot, audit = '--shot' in sys.argv, '--audit' in sys.argv
    only = [a for a in sys.argv[1:] if not a.startswith('--')]
    if only:
        pages = [x for x in pages if any(o in os.path.basename(x[0]) for o in only)]
    prof = tempfile.mkdtemp(prefix='rpv-telas-chrome-', dir=os.environ.get('RPV_TMP'))
    try:
        for path, w, h, meta in pages:
            name = os.path.basename(path)[:-5]
            line = f'{name}: {meta}'
            if shot:
                png = os.path.join(D, name + '.png')
                run_chrome([f'--screenshot={png}', 'file://' + path], w, h, prof)
                from PIL import Image
                with Image.open(png) as im:
                    line += f' png={im.size[0]}x{im.size[1]}'
            if audit:
                r = run_chrome(['--dump-dom', 'file://' + path], w, h, prof)
                m = re.search(r'<pre id="audit">(.*?)</pre>', r.stdout, re.S)
                line += '\n  audit: ' + (m.group(1).replace('&amp;', '&') if m else 'NONE')
            print(line, flush=True)
    finally:
        shutil.rmtree(prof, ignore_errors=True)


if __name__ == '__main__':
    main()
