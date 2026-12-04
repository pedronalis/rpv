# Responsive drawings of settings variant C: the settings panel (config) and its subtitle part (leg)
# at the real window sizes of the responsive contract. Text, icons and data come from variant C's generator
# (copied beside this file as variant-c-build.py); every measure here is variant C's design unit times
# u = min(h/1440, w/2560), held at the contract's pixel floors.
#
#   python3 build.py           writes <screen>-<w>x<h>.html
#   TMPDIR=<short dir> python3 build.py --shot   (Chrome refuses a long socket path; the scratchpad is too long)
#                              also captures each page to .png with headless Chrome (nice 19, scale 1)
#                              and writes audit.json (font floors, text outside the window, overlaps)
import importlib.util
import json
import os
import sys

D = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location('vc', os.path.join(D, 'variant-c-build.py'))
vc = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(vc)

FONTS = '../../../../../../../crates/rpv/assets/fonts'
FRAME = '../../../../frames/frame-312.jpg'

SIZES = ((3440, 1440), (2560, 1440), (1920, 1080), (1280, 1440), (1280, 720), (1080, 1920), (640, 360))
# Corrected brief: Medium is 0.85 <= a < 1.6, Tall is a < 0.85 (1280x1440, a = 0.89, is Medium).
CLASS_OVERRIDE = {}

# contract floors, px
TXT, PRI, TIME_MIN, ICON_MIN, TARGET = 14, 18, 32, 20, 32


def klass(w, h):
    if (w, h) in CLASS_OVERRIDE:
        base = CLASS_OVERRIDE[(w, h)]
    else:
        a = w / h
        base = 'wide' if a >= 1.6 else 'medium' if a >= 0.85 else 'tall'
    return base, (h < 720 or w < 1280)


class G:
    """Geometry of one window."""

    def __init__(self, w, h, drop=0, panel=None):
        self.w, self.h = w, h
        self.cls, self.compact = klass(w, h)
        # contract v2: the width reference depends on the class
        self.u = min(h / 1440, w / {'wide': 2560, 'medium': 1800, 'tall': 1440}[self.cls])
        self.rows = 1 if self.cls == 'wide' else 2
        # panel layout: 3 columns, 2 columns or one column with one section open
        self.panel = panel or ('one' if (self.cls == 'tall' or self.compact) else
                               'two' if self.cls == 'medium' else 'three')
        # secondary text dropped, in the contract's order: 1 clock, 2 volume number, 3 track label, 4 "de N" + series
        self.drop = max(drop, 2 if self.rows == 2 else 0)
        # the picture, letterboxed 16:9
        self.vw = min(w, h * 16 / 9)
        self.vh = self.vw * 9 / 16
        self.vx = (w - self.vw) / 2
        self.vy = (h - self.vh) / 2

    def f(self, design, floor=TXT):
        return max(design * self.u, floor)

    def s(self, design, floor=0.0):
        return max(design * self.u, floor)


def px(v):
    return f'{v:.2f}px'


def css(g):
    u = g.u
    S = lambda d, fl=0.0: px(g.s(d, fl))
    E = g.s(96, 20)  # edge margin
    # header
    num, of, series, title = g.f(96, PRI), g.f(26), g.f(26), g.f(44, PRI)
    # control bar
    ic, pp = g.f(44, ICON_MIN), g.f(60, ICON_MIN * 60 / 44)
    box, ppbox = max(ic, TARGET), max(pp, TARGET)
    lab = g.f(26)
    el, du = g.f(76, TIME_MIN), g.f(34)
    # panel text
    h2 = g.f(36, PRI)
    k, v, sup = g.f(31, PRI), g.f(27, PRI), g.f(18)
    kind = g.f(32, PRI)
    lw = g.f(58, PRI)           # ladder words
    lk = lw / 58                # ladder geometry follows its own text
    lh = 84 * lk
    sw = g.f(50, PRI)           # style names
    sk = sw / 50
    slh = 84 * sk
    secs = g.f(32, PRI)         # section names (one-column panel), drawn as a choice row
    fam = g.f(38, PRI)
    look_row = g.f(28, PRI)
    swd = max(30 * u, 18)       # swatch
    pad = g.s(17, 6)
    # ladder dots and track
    tw = max(4 * lk, 2)
    tcx = 18 * lk
    d_small, d_act = max(14 * lk, 8), max(22 * lk, 12)
    d_style_small, d_style_act = max(14 * sk, 8), max(22 * sk, 12)

    # panel placement
    if g.panel == 'three':
        box_w = min(g.w, 2560 * u)          # centred at its 16:9 width in ultrawide
        left = (g.w - box_w) / 2 + 180 * u
        cfg = (f'left:{px(left)};width:{px(box_w - 360 * u)};top:{S(318)};display:grid;'
               f'grid-template-columns:{S(600)} {S(690)} minmax(0,1fr);column-gap:{S(100)}')
    elif g.panel == 'two':
        cfg = (f'left:{S(180, 24)};right:{S(180, 24)};top:{S(318)};display:grid;'
               f'grid-template-columns:minmax(0,1fr) minmax(0,1fr);column-gap:{S(100, 32)}')
    else:
        # full width in Tall; elsewhere (a Wide or Medium panel that ran out of height) at most 640 px wide
        width = g.w - 2 * E if g.cls == 'tall' else min(g.w - 2 * E, 640)
        cfg = f'left:{px(E)};width:{px(width)};top:0px;display:block'

    # bar rows
    base = g.s(60, 16)
    row_gap = g.s(30, 12)

    return f'''
@font-face{{font-family:"Newsreader";src:url({FONTS}/Newsreader-VF.ttf) format("truetype");font-weight:200 800;font-style:normal;font-display:block}}
@font-face{{font-family:"Newsreader";src:url({FONTS}/Newsreader-Italic-VF.ttf) format("truetype");font-weight:200 800;font-style:italic;font-display:block}}
{vc.SUB_FACES}
{vc.FAMILY_FACES}
:root{{--w:#fff;--dim:rgba(255,255,255,.84);--soft:rgba(255,255,255,.72);--faint:rgba(255,255,255,.48);--track:rgba(255,255,255,.30)}}
*{{box-sizing:border-box;margin:0;padding:0}}
html,body{{width:{g.w}px;height:{g.h}px;overflow:hidden}}
body{{position:relative;background:#000;font-family:"Newsreader","Noto Serif CJK SC",serif;font-optical-sizing:auto;
  font-variant-numeric:lining-nums tabular-nums;color:var(--w);-webkit-font-smoothing:antialiased}}
.video{{position:absolute;left:{px(g.vx)};top:{px(g.vy)};width:{px(g.vw)};height:{px(g.vh)};object-fit:cover;display:block}}

/* corner vignettes, anchored to the window corners */
.vig{{position:absolute;pointer-events:none}}
.vig.tl{{left:0;top:0;width:{S(1200)};height:{S(420)};
  background:linear-gradient(180deg,rgba(0,0,0,.72) 0%,rgba(0,0,0,.38) 45%,rgba(0,0,0,0) 100%);
  -webkit-mask-image:linear-gradient(90deg,#000 0%,rgba(0,0,0,.75) 40%,transparent 100%)}}
.vig.bl{{left:0;bottom:0;width:{S(1900)};height:{S(400)};
  background:linear-gradient(0deg,rgba(0,0,0,.76) 0%,rgba(0,0,0,.40) 45%,rgba(0,0,0,0) 100%);
  -webkit-mask-image:linear-gradient(90deg,#000 0%,rgba(0,0,0,.8) 50%,transparent 100%)}}
.vig.br{{right:0;bottom:0;width:{S(1100)};height:{S(400)};
  background:linear-gradient(0deg,rgba(0,0,0,.74) 0%,rgba(0,0,0,.40) 45%,rgba(0,0,0,0) 100%);
  -webkit-mask-image:linear-gradient(270deg,#000 0%,rgba(0,0,0,.75) 40%,transparent 100%)}}
.vig.floor{{left:0;bottom:0;width:100%;height:{S(140)};background:linear-gradient(0deg,rgba(0,0,0,.52),rgba(0,0,0,0))}}
.dim{{position:absolute;inset:0;background:rgba(6,6,9,.55)}}

/* header */
.ep{{position:absolute;left:{px(E)};top:{S(64, 12)};right:{px(E)};display:flex;align-items:last baseline;gap:{px(22 * num / 96)}}}
.ep .num{{font-size:{px(num)};line-height:1;font-weight:360;letter-spacing:-.02em;font-variation-settings:"opsz" 72}}
.ep .of{{font-size:{px(of)};color:var(--soft);margin-left:{px(-10 * num / 96)};white-space:nowrap}}
.ep .stack{{display:flex;flex-direction:column;margin-left:{px(14 * num / 96)};min-width:0}}
.ep .series{{font-size:{px(series)};font-style:italic;font-weight:500;line-height:1.25;white-space:nowrap}}
.ep .title{{font-size:{px(title)};font-weight:400;line-height:1.05;font-variation-settings:"opsz" 72;
  display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden}}

/* control bar */
.ctl svg{{width:{px(ic)};height:{px(ic)};display:block;fill:none;stroke:var(--w);stroke-width:3.2;stroke-linecap:round;stroke-linejoin:round}}
.ctl .pp svg{{width:{px(pp)};height:{px(pp)};stroke-width:3}}
.ctl .b{{position:relative;width:{px(box)};height:{px(box)};display:flex;align-items:center;justify-content:center;flex:none}}
.ctl .pp.b{{width:{px(ppbox)};height:{px(ppbox)}}}
.ctl .grp{{display:flex;align-items:center;gap:{S(16, 6)}}}
.ctl .slider{{position:relative;width:{S(130, 48)};height:{S(4, 3)};background:var(--track);flex:none}}
.ctl .slider i{{position:absolute;left:0;top:0;bottom:0;background:var(--w)}}
.ctl .lab{{font-size:{px(lab)};color:var(--soft);white-space:nowrap;line-height:1}}
.ctl .on::after{{content:"";position:absolute;left:50%;width:{px(28 * ic / 44)};margin-left:{px(-14 * ic / 44)};
  bottom:{px(-(14 * ic / 44 - (box - ic) / 2))};height:{px(max(3 * u, 2))};background:var(--w)}}
.ctl .sp{{width:{S(26, 4)};flex:none}}
.ctl{{position:absolute;display:flex;align-items:center;gap:{S(34, 4)}}}
.ctl .side{{display:flex;align-items:center;gap:{S(34, 4)}}}
.el{{font-size:{px(el)};font-weight:380;line-height:1;font-variation-settings:"opsz" 72;white-space:nowrap}}
.du{{font-size:{px(du)};font-weight:450;color:var(--dim);white-space:nowrap}}
.prog{{position:relative;height:{S(10, 4)};background:linear-gradient(rgba(255,255,255,.34),rgba(255,255,255,.34)),rgba(0,0,0,.45)}}
.prog .played{{position:absolute;left:0;top:0;bottom:0;background:var(--w)}}
.prog .cut{{position:absolute;top:0;bottom:0;width:{S(5, 2)};margin-left:{px(-g.s(5, 2) / 2)};background:rgba(0,0,0,.9)}}

/* one row: controls bottom-left, time bottom-right, progress on the bottom edge */
.r1 .ctl{{left:{px(E - 6 * u - (box - ic) / 2)};bottom:{px(base - (box - ic) / 2 if ic < box else base)}}}
.r1 .time{{position:absolute;right:{px(E)};bottom:{px(base - 14 * u)};display:flex;align-items:baseline;gap:{S(16, 6)}}}
.r1 .prog{{position:absolute;left:0;right:0;bottom:0}}
/* two rows: row 1 = current time, progress line, duration; row 2 = transport and volume left, panels right */
.r2 .ctl{{left:{px(E - (box - ic) / 2)};right:{px(E - (box - ic) / 2)};bottom:{px(base)};justify-content:space-between}}
.r2 .time{{position:absolute;left:{px(E)};right:{px(E)};bottom:{px(base + ppbox + row_gap)};display:flex;align-items:center;gap:{S(28, 12)}}}
.r2 .time .prog{{flex:1}}
.r2 .time .du{{font-size:{px(g.f(34))}}}

/* panel */
.cfg{{position:absolute;{cfg};align-items:start}}
.cfg h2{{font-size:{px(h2)};font-style:italic;font-weight:400;color:var(--dim);margin:0 0 {S(18, 6)} {S(2)};line-height:1.2}}
.cfg .col > h2:not(:first-child){{margin-top:{S(58, 18)}}}

.lad{{position:relative;margin:0 0 {S(30, 8)} 0}}
.st{{position:relative;padding-left:{px(60 * lk)};color:rgba(255,255,255,.40)}}
.st .w{{display:block;font-size:{px(lw)};line-height:{px(lh)};font-weight:360;font-variation-settings:"opsz" 72;white-space:nowrap}}
.st::before{{content:"";position:absolute;left:{px(tcx - tw / 2)};width:{px(tw)};top:{px(-lh / 2)};height:{px(lh)};background:var(--track)}}
.st:first-child::before{{display:none}}
.st::after{{content:"";position:absolute;left:{px(tcx - d_small / 2)};top:{px(lh / 2 - d_small / 2)};width:{px(d_small)};height:{px(d_small)};border-radius:50%;box-sizing:border-box;
  border:{px(max(2 * lk, 1.5))} solid rgba(255,255,255,.42);background:rgba(10,10,14,.9);z-index:1}}
.st.inc{{color:var(--soft)}}
.st.inc::before,.st.act::before{{background:var(--w)}}
.st.inc::after{{background:var(--w);border-color:var(--w)}}
.st.act{{color:var(--w)}}
.st.act::after{{left:{px(tcx - d_act / 2)};top:{px(lh / 2 - d_act / 2)};width:{px(d_act)};height:{px(d_act)};background:var(--w);border:0}}
.st.off{{color:rgba(255,255,255,.26)}}
.st.off .w{{text-decoration:line-through;text-decoration-thickness:{px(max(3 * lk, 1.5))};text-decoration-color:rgba(255,255,255,.66)}}
.st.off::before{{background:repeating-linear-gradient(180deg,rgba(255,255,255,.26) 0 {px(8 * lk)},transparent {px(8 * lk)} {px(16 * lk)})}}
.st.off::after{{display:none}}

.kind{{display:flex;flex-wrap:wrap;align-items:baseline;column-gap:{px(34 * kind / 32)};font-size:{px(kind)};line-height:1;margin:0 0 {S(6, 2)} 0;white-space:nowrap}}
.kind span{{color:var(--faint)}}
.kind span.on{{color:var(--w)}}
.kind span.on::before,.op .v span.on::before,.secs span.on::before{{content:"";display:inline-block;border-radius:50%;background:currentColor;
  width:var(--d);height:var(--d);margin-right:calc(var(--d) + 2px);vertical-align:var(--dy)}}
.kind{{--d:{px(11 * kind / 32)};--dy:.06em}}
.op .v{{--d:{px(9 * v / 27)};--dy:.07em}}

.op{{display:flex;flex-wrap:wrap;row-gap:{S(8, 4)};align-items:baseline;justify-content:space-between;column-gap:{px(30 * v / 27)};padding:{px(pad)} 0;border-top:1px solid rgba(255,255,255,.16)}}
.op .k{{font-size:{px(k)};font-weight:400;line-height:1.15;color:var(--dim);white-space:nowrap}}
.op .v{{display:flex;align-items:baseline;gap:{px(26 * v / 27)};font-size:{px(v)};white-space:nowrap}}
.op .v span{{color:var(--faint)}}
.op .v span.on{{color:var(--w)}}
.op .v.ord span{{color:var(--dim)}}
.op .v.ord sup{{font-size:{px(sup)};color:var(--soft);margin-right:{px(6 * v / 27)};position:relative;top:{px(-8 * v / 27)};vertical-align:baseline}}
.op > .v,.op > .sws{{margin-left:auto}}
.op .v .go{{color:var(--w)}}
.op .v i.chev{{font-style:normal;color:var(--faint);font-size:{px(g.f(30))};margin-left:{px(-10 * v / 27)}}}

.look{{font-family:"rpv-sub",sans-serif;font-synthesis:none;white-space:nowrap}}
span.look.padrao{{font-weight:400;color:#fff;text-shadow:{vc.outline(2)},{vc.SOFT}}}
span.look.caixa{{font-weight:400;color:#fff;background:rgba(0,0,0,.78);padding:0 .22em;-webkit-box-decoration-break:clone}}
span.look.amarelo{{font-weight:400;color:#ffe23d;text-shadow:{vc.outline(2)},{vc.SOFT}}}
span.look.anime{{font-weight:700;color:#fff1a0;text-shadow:{vc.outline(2)},{vc.SOFT}}}
.op .look.row{{font-size:{px(look_row)}}}

.styles .st::before{{display:none}}
.styles .st{{padding-left:{px(60 * sk)}}}
.styles .st .w{{font-size:{px(sw)};line-height:{px(slh)}}}
.styles .st::after{{left:{px(18 * sk - d_style_small / 2)};top:{px(slh / 2 - d_style_small / 2)};width:{px(d_style_small)};height:{px(d_style_small)};border-width:{px(max(2 * sk, 1.5))}}}
.styles .st.act::after{{left:{px(18 * sk - d_style_act / 2)};top:{px(slh / 2 - d_style_act / 2)};width:{px(d_style_act)};height:{px(d_style_act)}}}
.styles .st .look{{opacity:.8}}
.styles .st.act .look{{opacity:1}}
.styles .kind{{margin-top:{S(2)};color:var(--soft)}}
.styles .kind span{{color:var(--soft)}}
.lacts{{margin:{px(-2 * u)} 0 {S(36, 10)} 0}}
.styles.inrow{{display:flex;flex-wrap:wrap;column-gap:{px(28 * sk)}}}
.sacts{{margin:{S(6)} 0 {S(6)} 0}}
.sacts span{{color:var(--soft)}}
.lacts span{{color:var(--soft)}}
.op.wk{{flex-wrap:nowrap}}
.op.wk .k{{white-space:normal;flex:0 1 auto;min-width:0}}
.op.wk > .v{{flex:none}}

.sws{{display:flex;align-items:center;gap:{px(18 * swd / 30)};align-self:center;padding-right:{px(8 * swd / 30)}}}
.sw{{display:block;width:{px(swd)};height:{px(swd)};border-radius:50%;box-shadow:inset 0 0 0 1.5px rgba(255,255,255,.38);flex:none}}
.sw.on{{box-shadow:inset 0 0 0 1.5px rgba(255,255,255,.38),0 0 0 {px(5 * swd / 30)} rgba(8,8,12,.92),0 0 0 {px(8 * swd / 30)} #fff}}
.op .sub{{flex-basis:100%;display:flex;justify-content:flex-end}}

/* one column: the section names first, the open one in white */
.secs{{display:flex;flex-wrap:wrap;align-items:baseline;column-gap:{px(40 * secs / 36)};row-gap:{px(8 * secs / 36)};
  font-size:{px(secs)};line-height:1.2;margin:0 0 {px(18 * secs / 36)} 0;white-space:nowrap;--d:{px(11 * secs / 32)};--dy:.06em}}
.secs span{{color:var(--faint)}}
.secs span.on{{color:var(--w)}}
.one h2{{margin-top:{S(40, 14)} !important}}

/* the sample line, in the active style, placed by the page script */
.sample{{position:absolute;text-align:center;line-height:1.2}}
.sample .look{{display:inline;white-space:normal;line-height:1.2}}
.fams .fam{{font-size:{px(fam)}}}
'''


def icon(k, on=False, cls=''):
    c = ' '.join(x for x in ('b', cls, 'on' if on else '') if x)
    return f'<div class="{c}">{vc.I[k]}</div>'


def controls(g, s):
    vol_lab = '' if g.drop >= 2 else '<span class="lab">65</span>'
    trk_lab = '' if g.drop >= 3 else f'<span class="lab">{s["track"]}</span>'
    left = (icon('prev') + icon('pause', cls='pp') + icon('next') + '<div class="sp"></div>'
            + f'<div class="grp">{icon("vol")}<div class="slider"><i style="width:65%"></i></div>{vol_lab}</div>')
    right = (f'<div class="grp">{icon("tracks")}{trk_lab}</div>'
             + icon('info') + icon('gear', on=True) + icon('exitfs'))
    if g.rows == 1:
        return f'<div class="ctl">{left}<div class="sp"></div>{right}</div>'
    return f'<div class="ctl"><div class="side">{left}</div><div class="side">{right}</div></div>'


PROG = ('<div class="prog"><div class="played" style="width:22.334%"></div>'
        '<i class="cut" style="left:6.442%"></i><i class="cut" style="left:93.558%"></i></div>')


def timebar(g):
    if g.rows == 1:
        return '<div class="time"><span class="el">05:12</span><span class="du">/ 23:17</span></div>' + PROG
    return f'<div class="time"><span class="el">05:12</span>{PROG}<span class="du">23:17</span></div>'


def header(g, s):
    pre, of = s['ep']
    of = '' if g.drop >= 4 else f'<span class="of">{of}</span>'
    series = '' if g.drop >= 4 else '<span class="series">Bokurano</span>'
    return (f'<div class="ep"><span class="num">18</span>{of}'
            f'<span class="stack">{series}<span class="title">{s["title"]}</span></span></div>')


# variant C's visual order of the sections: modes first
SEC_ORDER = (1, 2, 0, 3, 4)


def sec_list(s, active):
    return '<div class="secs">' + ''.join(
        f'<span class="{"on" if i == active else ""}">{s["sec"][i]}</span>' for i in SEC_ORDER) + '</div>'


def style_row(s):
    return vc.op(s['style'], f'<span class="v"><span class="look anime row">{s["styles"][3]}</span>'
                             f'<i class="chev">›</i></span>')


def config_panel(g, lang='pt', pic=4, mot=2):
    s = vc.L[lang]
    kind = ('<div class="kind">' + ''.join(f'<span class="{"on" if i == 1 else ""}">{k}</span>'
                                            for i, k in enumerate(s['kind'])) + '</div>')
    imagem = (vc.ladder(s['pic'], pic, sub=kind)
              + vc.op(s['edge'][0], vc.choice(s['edge'][1], act=1))
              + vc.op(s['hw'][0], vc.choice(s['hw'][1])))
    movimento = (vc.ladder(s['mot'], mot, unavailable=(3,))
                 + vc.op(s['pace'][0], vc.choice(s['pace'][1]))
                 + vc.op(s['drop'][0], vc.choice(s['drop'][1])))
    idiomas = (vc.op(s['ui'], vc.choice(vc.ENDONYMS, act=vc.UI_INDEX[lang]))
               + vc.op(s['audio'][0], vc.order(s['audio'][1]))
               + vc.op(s['subs'][0], vc.order(s['subs'][1])))
    legenda = (style_row(s) + vc.op(s['pos'][0], vc.choice(s['pos'][1]))
               + vc.op(s['apply'][0], vc.choice(s['apply'][1], act=1)))
    repro = (vc.op(s['auto'][0], vc.choice(s['auto'][1]))
             + vc.op(s['resume'][0], vc.choice(s['resume'][1])))
    h = lambda i: f'<h2>{s["sec"][i]}</h2>'
    if g.panel == 'three':
        cols = (h(1) + imagem, h(2) + movimento, h(0) + idiomas + h(3) + legenda + h(4) + repro)
    elif g.panel == 'two':
        # the third column goes under the first two
        cols = (h(1) + imagem + h(0) + idiomas, h(2) + movimento + h(3) + legenda + h(4) + repro)
    else:
        return '<div class="cfg one"><div class="col">' + sec_list(s, 1) + imagem + '</div></div>'
    return '<div class="cfg">' + ''.join(f'<div class="col">{c}</div>' for c in cols) + '</div>'


def leg_panel(g, lang='pt'):
    s = vc.L[lang]
    st = vc.MEU_ANIME
    styles = vc.style_list(s)
    pos_apply = (vc.op(s['pos'][0], vc.choice(s['pos'][1]))
                 + vc.op(s['apply'][0], vc.choice(s['apply'][1], act=1), cls='wk'))
    fields = vc.fields(s, st)  # '<div class="col"><h2>Estilo</h2>...</div>'
    sample = f'<div class="sample"><span class="look {st["look"]}">{s["sample"]}</span></div>'
    if g.panel in ('three', 'two'):
        col1 = f'<div class="col"><h2>{s["sec"][3]}</h2>' + styles + pos_apply + '</div>'
        cols = col1 + fields + ('<div class="col"></div>' if g.panel == 'three' else '')
        return '<div class="cfg">' + cols + '</div>' + sample
    inner = fields[len('<div class="col">'):-len('</div>')]
    if g.h < 720:
        # a short window lays the styles out in one row, so the start of the fields shows above the fade;
        # the active style's actions move to their own row under it
        acts = '<div class="kind">' + ''.join(f'<span>{a}</span>' for a in s['acts']) + '</div>'
        styles = styles.replace(acts, '').replace('<div class="lad styles">', '<div class="lad styles inrow">', 1)
        styles = styles.replace('</div><div class="kind lacts">', '</div>' + acts.replace('"kind"', '"kind sacts"') + '<div class="kind lacts">', 1)
    return ('<div class="cfg one"><div class="col">' + sec_list(s, 3) + styles + inner + pos_apply
            + '</div></div>' + sample)


# Placement done in the page, from the drawn boxes (so it follows the real text metrics):
#  - the panel starts under the header;
#  - the sample sits where the engine draws it (a twelfth of the picture height over the picture's foot),
#    lifted at least 16 px clear of the control bar, and in Wide at variant C's lifted line;
#  - rows that do not fit above the sample and the bar are left out whole, and listed in data-cut.
SCRIPT = r'''
<script>
document.fonts.ready.then(function(){
const U=%(u)s, VX=%(vx)s, VY=%(vy)s, VW=%(vw)s, VH=%(vh)s, WIDE=%(wide)s, H=innerHeight;
const r=e=>e.getBoundingClientRect();
const cfg=document.querySelector('.cfg'), ep=document.querySelector('.ep');
const gap=Math.max(24*U,16);
let barTop=Math.min(...[...document.querySelectorAll('.ctl .b,.time .el,.time .du,.r2 .time')].map(e=>r(e).top));
const top0=parseFloat(getComputedStyle(cfg).top);
const epB=Math.max(...[...ep.querySelectorAll('span')].map(e=>r(e).bottom));
cfg.style.top=(cfg.classList.contains('one') ? epB+Math.max(40*U,16) : Math.max(top0, epB+Math.max(40*U,16)))+'px';
let limit=barTop-gap;
const sm=document.querySelector('.sample');
if(sm){
  const fs=Math.max(VH/24,14);
  sm.style.fontSize=fs+'px';
  sm.style.left=(VX+VW*0.1)+'px'; sm.style.width=(VW*0.8)+'px';  // at most 80 percent of the picture, then wrap
  // baseline where the engine draws it; the 1.2 line box ends .212 em under the baseline
  let base=VY+VH-VH/12;
  if(WIDE) base=Math.min(base, VY+1250*U);
  // measure the drawn baseline of the last line (a zero-height mark sits on it) and put it on the target
  const mark=document.createElement('i'); mark.style.cssText='display:inline-block;width:0;height:0;vertical-align:baseline';
  sm.querySelector('.look').appendChild(mark);
  sm.style.top='0px';
  const b0=r(mark).bottom, foot0=r(sm).bottom;
  let shift=base-b0;
  if(foot0+shift>barTop-16) shift=barTop-16-foot0;
  sm.style.top=shift+'px';
  const foot=r(sm).bottom, hgt=r(sm).height;
  // the picture shows through around the sample (variant C: .55 over the panel, .2 at the sample)
  const st=foot-hgt, d=document.querySelector('.dim');
  d.style.background=`linear-gradient(180deg,rgba(6,6,9,.55) 0,rgba(6,6,9,.55) ${st-100*U}px,rgba(6,6,9,.2) ${st-20*U}px,`+
    `rgba(6,6,9,.2) ${foot+43*U}px,rgba(6,6,9,${foot+183*U<H?'.55':'.4'}) ${Math.min(foot+183*U,H)}px,rgba(6,6,9,${foot+183*U<H?'.55':'.4'}) ${H}px)`;
  limit=Math.min(limit, r(sm).top-gap);
}
// contract v2: a panel taller than its room scrolls; no scrollbar, a soft fade at the cut edge
const cut=[];
const top=r(cfg).top, room=limit-top;
if(cfg.scrollHeight>room+0.5){
  const fade=Math.max(48*U,28);
  cfg.style.height=room+'px'; cfg.style.overflow='hidden';
  cfg.style.webkitMaskImage=cfg.style.maskImage=`linear-gradient(180deg,#000 0,#000 ${room-fade}px,transparent ${room}px)`;
  const rows=[...cfg.querySelectorAll('.secs, h2, .st, .kind, .op')];
  for(const e of rows) if(r(e).bottom>limit-fade+0.5 && !e.parentElement.closest('.st')) cut.push((e.querySelector('.k,.w')||e).textContent.trim().slice(0,40)+(r(e).top<limit?' (under the fade)':''));
}
document.body.dataset.cut=JSON.stringify(cut);
document.body.dataset.ready='1';
});
</script>'''


def page(g, screen):
    s = vc.L['pt']
    content = config_panel(g) if screen == 'config' else leg_panel(g)
    body = (f'<img class="video" src="{FRAME}" alt="">'
            + '<div class="dim"></div><div class="vig floor"></div><div class="vig tl"></div>'
              '<div class="vig bl"></div><div class="vig br"></div>'
            + header(g, s) + content + controls(g, s) + timebar(g))
    script = SCRIPT % dict(u=g.u, vx=g.vx, vy=g.vy, vw=g.vw, vh=g.vh, wide='true' if g.cls == 'wide' else 'false')
    return f'''<!doctype html>
<!-- Settings panel, variant C, responsive: {screen} at {g.w}x{g.h} ({g.cls}{", compact" if g.compact else ""}, u={g.u:.4f}). Fonts: Newsreader (OFL); subtitle looks use installed faces via local(). -->
<html lang="pt-BR"><head><meta charset="utf-8"><title>{screen}-{g.w}x{g.h}</title>
<style>{css(g)}</style></head>
<body class="r{g.rows} {g.cls}{" compact" if g.compact else ""}">
{body}
{script}
</body></html>'''


def write(screen, w, h, drop=0, panel=None):
    g = G(w, h, drop, panel)
    name = f'{screen}-{w}x{h}'
    open(os.path.join(D, name + '.html'), 'w').write(page(g, screen))
    return g, name


PANEL_OVERRIDE = {}


# contract v2 redoes only these sizes; the other captures stay as drawn against v1
REDO = ((1280, 1440), (1080, 1920), (640, 360))


if __name__ == '__main__':
    for screen in ('config', 'leg'):
        for w, h in REDO:
            write(screen, w, h, panel=PANEL_OVERRIDE.get((screen, w, h)))
    if '--shot' in sys.argv:
        import shoot
        shoot.main()
