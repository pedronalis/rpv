import os
D = os.path.dirname(os.path.abspath(__file__))
TOTAL = 23*60+17
CHAPTERS = [(0, 'Abertura'), (90, 'Episódio'), (21*60+47, 'Encerramento')]

FONT = '<link rel="preconnect" href="https://fonts.googleapis.com"><link rel="preconnect" href="https://fonts.gstatic.com" crossorigin><link href="https://fonts.googleapis.com/css2?family=Newsreader:ital,opsz,wght@0,6..72,200..600;1,6..72,200..600&display=block" rel="stylesheet">'

GEAR = ('M20.51 10.96 L21.34 6.20 L26.66 6.20 L27.49 10.96 L30.75 12.31 L34.71 9.53 L38.47 13.29 L35.69 17.25 '
        'L37.04 20.51 L41.80 21.34 L41.80 26.66 L37.04 27.49 L35.69 30.75 L38.47 34.71 L34.71 38.47 L30.75 35.69 '
        'L27.49 37.04 L26.66 41.80 L21.34 41.80 L20.51 37.04 L17.25 35.69 L13.29 38.47 L9.53 34.71 L12.31 30.75 '
        'L10.96 27.49 L6.20 26.66 L6.20 21.34 L10.96 20.51 L12.31 17.25 L9.53 13.29 L13.29 9.53 L17.25 12.31Z')
I = {
 'prev':'<svg viewBox="0 0 48 48"><path d="M13 12v24"/><path d="M35 12 18 24l17 12z"/></svg>',
 'play':'<svg viewBox="0 0 48 48"><path d="M16 10.5 37 24 16 37.5z"/></svg>',
 'pause':'<svg viewBox="0 0 48 48"><path d="M18 11v26M30 11v26"/></svg>',
 'next':'<svg viewBox="0 0 48 48"><path d="M35 12v24"/><path d="M13 12l17 12-17 12z"/></svg>',
 'vol':'<svg viewBox="0 0 48 48"><path d="M7 19h7l10-8v26l-10-8H7z"/><path d="M30.5 18.5q4.5 5.5 0 11"/><path d="M35 13.5q9.5 10.5 0 21"/></svg>',
 'tracks':'<svg viewBox="0 0 48 48"><rect x="6" y="11" width="36" height="26" rx="2"/><path d="M12 25h9M25 25h11M12 31h16M32 31h4"/></svg>',
 'info':'<svg viewBox="0 0 48 48"><circle cx="24" cy="24" r="17"/><path d="M24 22v11"/><circle cx="24" cy="16" r="1.3" fill="#fff" stroke="none"/></svg>',
 'gear':f'<svg viewBox="0 0 48 48"><path d="{GEAR}"/><circle cx="24" cy="24" r="5.5"/></svg>',
 'exitfs':'<svg viewBox="0 0 48 48"><path d="M18 8v10H8M30 8v10h10M18 40V30H8M30 40V30h10"/></svg>',
}

def secs(t): m, s = t.split(':'); return int(m)*60+int(s)
def chapter(s): return [n for c, n in CHAPTERS if c <= s][-1]

def controls(paused=False, on=None):
    def b(k, inner):
        return f'<div class="{"on" if on==k else ""}">{inner}</div>'
    return ('<div class="ctl">'
            + b('prev', I['prev']) + f'<div class="pp">{I["play"] if paused else I["pause"]}</div>' + b('next', I['next'])
            + '<div class="gap"></div>'
            + f'<div class="grp">{I["vol"]}<div class="slider"><i style="width:65%"></i></div><span class="lab">65</span></div>'
            + '<div class="gap"></div>'
            + f'<div class="grp">{b("tracks", I["tracks"])}<span class="lab">Português · Português</span></div>'
            + b('info', I['info']) + b('gear', I['gear']) + b('exitfs', I['exitfs']) + '</div>')

def ep(num='18'):
    return (f'<div class="ep"><span class="num">{num}</span><span class="of">de 24</span>'
            '<span class="stack"><span class="series">Bokurano</span><span class="title">Realidade</span></span></div>')

def time(t, clock=None):
    c = f'<span class="clock">{clock}</span>' if clock else ''
    return f'<div class="time">{c}<span class="el">{t}</span><span class="du">/ 23:17</span></div>'

def prog(t, hover=None):
    p = secs(t)/TOTAL*100
    cuts = ''.join(f'<i class="cut" style="left:{c/TOTAL*100:.3f}%"></i>' for c, _ in CHAPTERS[1:])
    dot = f'<div class="dot" style="left:{p:.3f}%"></div>'
    if hover is None:
        return f'<div class="prog"><div class="played" style="width:{p:.3f}%"></div>{cuts}{dot}</div>'
    h = secs(hover)/TOTAL*100
    x = secs(hover)/TOTAL*2560
    return (f'<div class="prog hover"><div class="played" style="width:{p:.3f}%"></div>'
            f'<div class="ahead" style="left:{p:.3f}%;width:{h-p:.3f}%"></div>{cuts}{dot}</div>'
            f'<div class="hov" style="left:{x:.1f}px"><b>{hover} <em>· {chapter(secs(hover))}</em></b><i></i></div>')

def page(name, frame, body, css=''):
    html = f'''<!doctype html>
<!-- Fonte: Newsreader (SIL Open Font License, Google Fonts) -->
<html lang="pt-BR"><head><meta charset="utf-8"><title>{name}</title>{FONT}
<link rel="stylesheet" href="style.css">
<style>body{{background-image:url(../frames/{frame})}}{css}</style></head>
<body>
{body}
</body></html>'''
    open(os.path.join(D, name + '.html'), 'w').write(html)

CORNERS = '<div class="vig floor"></div><div class="vig tl"></div><div class="vig bl"></div><div class="vig br"></div>'
VEIL = '<div class="dim deep"></div>'

# 1 — controles (tocando, mouse acabou de mexer, hover sobre o trilho)
page('1-barra', 'frame-655.jpg',
     CORNERS + ep() + controls() + time('10:55', '11:32 · termina 11:44') + prog('10:55', hover='14:02'))

# 2 — pausa
page('2-pausa', 'frame-312.jpg',
     '<div class="dim"></div>' + CORNERS + ep() + controls(paused=True) + time('05:12', '11:20 · termina 11:38') + prog('05:12'))

# 3 — volume (aviso rápido na borda direita, sem controles)
VOL_CSS = '''
.notice{position:absolute;right:var(--edge);top:470px;height:500px;display:flex;align-items:stretch;gap:36px}
.notice .read{position:relative;width:200px}
.notice .val{position:absolute;right:0;font-size:112px;font-weight:360;line-height:1;font-variation-settings:"opsz" 72;transform:translateY(-60%)}
.notice .ico{position:absolute;right:2px;bottom:-6px;width:40px;height:40px;fill:none;stroke:var(--dim);stroke-width:3;stroke-linecap:round;stroke-linejoin:round}
.notice .gauge{position:relative;width:5px;background:linear-gradient(rgba(255,255,255,.3),rgba(255,255,255,.3)),rgba(0,0,0,.4)}
.notice .gauge i{position:absolute;left:0;right:0;bottom:0;background:var(--w)}
.notice .gauge b{position:absolute;left:-9px;width:23px;height:3px;background:var(--w)}
'''
page('3-volume', 'frame-1004.jpg',
     '<div class="vig r"></div>'
     '<div class="notice"><div class="read"><span class="val" style="top:35%">65</span>'
     + I['vol'].replace('<svg ', '<svg class="ico" ') +
     '</div><div class="gauge"><i style="height:65%"></i><b style="top:35%"></b></div></div>', VOL_CSS)

# 4 — faixas
TR_CSS = '''
.sheet{position:absolute;left:0;right:0;top:50%;transform:translateY(-54%);display:flex;justify-content:center;gap:220px}
.col{width:760px}
.col h2{font-size:38px;font-style:italic;font-weight:400;color:var(--dim);margin-bottom:46px;padding-left:2px}
.it{position:relative;margin-bottom:44px;color:var(--faint)}
.it .n{display:block;font-size:84px;line-height:1.02;font-weight:350;font-variation-settings:"opsz" 72}
.it .d{display:block;font-size:34px;line-height:1.3;margin-top:6px}
.it.act{color:var(--w)}
.it.act .d{color:var(--dim)}
.it.act::before{content:"";position:absolute;left:-50px;top:38px;width:18px;height:18px;border-radius:50%;background:var(--w)}
'''
TRACKS = ('<div class="sheet">'
  '<div class="col"><h2>Áudio</h2>'
  '<div class="it act"><span class="n">Português</span><span class="d">Álamo AC3 2.0</span></div>'
  '<div class="it"><span class="n">Japonês</span><span class="d">Japonês AC3 2.0</span></div></div>'
  '<div class="col"><h2>Legenda</h2>'
  '<div class="it act"><span class="n">Português</span><span class="d">Joseph, Hakamatsu &amp; markubex · ASS</span></div>'
  '<div class="it"><span class="n">Inglês</span><span class="d">Dekinai · ASS</span></div>'
  '<div class="it"><span class="n">Sem legenda</span></div></div>'
  '</div>')
page('4-faixas', 'frame-312.jpg',
     VEIL + CORNERS + ep() + TRACKS + controls(on='tracks') + time('05:12') + prog('05:12'), TR_CSS)

# 5 — informações
INFO_CSS = '''
.spec{position:absolute;left:50%;top:50%;transform:translate(-50%,-52%);display:grid;grid-template-columns:300px 1100px;column-gap:64px}
.spec dt,.spec dd{padding:26px 0;border-top:1px solid rgba(255,255,255,.16)}
.spec dt{font-size:34px;font-style:italic;color:var(--dim);text-align:right;line-height:56px}
.spec dd{font-size:46px;line-height:56px;font-weight:400}
.spec dd small{display:block;font-size:34px;line-height:1.4;color:var(--dim);margin-top:4px}
.spec .first{border-top:0}
'''
INFO = ('<dl class="spec">'
  '<dt class="first">Arquivo</dt><dd class="first">Bokurano 18 - Realidade.mkv<small>524 MB · 23:17</small></dd>'
  '<dt>Vídeo</dt><dd>H.264 High 10<small>1280×720 · 23,976 quadros/s · decodificado no processador</small></dd>'
  '<dt>Áudio</dt><dd>AC-3 2.0<small>48 kHz</small></dd>'
  '<dt>Legenda</dt><dd>ASS</dd>'
  '<dt>Tela</dt><dd>2560×1440<small>165 Hz · SDR</small></dd>'
  '</dl>')
page('5-info', 'frame-1004.jpg',
     VEIL + CORNERS + ep() + INFO + controls(on='info') + time('16:44') + prog('16:44'), INFO_CSS)

# 6 — próximo episódio
NX_CSS = '''
.next{position:absolute;left:var(--edge);bottom:calc(var(--base) + 4px)}
.next .row{display:flex;align-items:last baseline;gap:30px}
.next .num{font-size:96px;line-height:.9;font-weight:360;letter-spacing:-.02em;font-variation-settings:"opsz" 72}
.next .stack{display:flex;flex-direction:column;gap:2px}
.next .lbl{font-size:28px;font-style:italic;font-weight:500;color:var(--w);line-height:1.2}
.next .t{font-size:56px;line-height:1;font-weight:400;font-variation-settings:"opsz" 72}
.next .cd{display:flex;align-items:center;gap:18px;margin-top:28px}
.next .cd .line{position:relative;width:400px;height:4px;background:linear-gradient(rgba(255,255,255,.3),rgba(255,255,255,.3)),rgba(0,0,0,.4)}
.next .cd .line i{position:absolute;left:0;top:0;bottom:0;background:var(--w)}
.next .cd b{font-size:30px;font-weight:450;line-height:1}
'''
NEXT = ('<div class="next"><div class="row"><span class="num">19</span>'
        '<span class="stack"><span class="lbl">Próximo</span><span class="t">Mãe</span></span></div>'
        '<div class="cd"><div class="line"><i style="width:80%"></i></div><b>8</b></div></div>')
page('6-proximo', 'frame-1004.jpg',
     '<div class="vig floor"></div><div class="vig bl"></div><div class="vig br"></div>' + NEXT + time('23:05') + prog('23:05'), NX_CSS)

# 7 — configurações
CF_CSS = '''
.cfg{position:absolute;left:0;right:0;top:50%;transform:translateY(-55%);display:flex;justify-content:center;gap:140px}
.cfg .col{width:1030px}
.cfg h2{font-size:36px;font-style:italic;font-weight:400;color:var(--dim);margin:0 0 14px 2px}
.cfg h2:not(:first-child){margin-top:64px}
.op{display:flex;align-items:baseline;justify-content:space-between;gap:40px;padding:22px 0;border-top:1px solid rgba(255,255,255,.16)}
.op .k{font-size:44px;font-weight:400;line-height:1.1;font-variation-settings:"opsz" 72;white-space:nowrap}
.op .k small{font-size:26px;color:var(--soft);margin-left:14px;letter-spacing:.04em}
.op .v{display:flex;align-items:baseline;gap:34px;font-size:34px;white-space:nowrap}
.op .v span{color:var(--faint);display:inline-flex;align-items:center}
.op .v span.act{color:var(--w)}
.op .v span.act::before{content:"";width:12px;height:12px;border-radius:50%;background:var(--w);margin-right:14px;transform:translateY(-3px)}
.op .v.ord span{color:var(--w);display:inline}
.op .v.ord sup{font-size:22px;color:var(--soft);margin-right:8px;vertical-align:baseline;position:relative;top:-10px}
'''
def choice(*opts, act=0):
    return '<span class="v">' + ''.join(f'<span class="{"act" if i==act else ""}">{o}</span>' for i, o in enumerate(opts)) + '</span>'
def order(*opts):
    return '<span class="v ord">' + ''.join(f'<span><sup>{i+1}</sup>{o}</span>' for i, o in enumerate(opts)) + '</span>'
def op(k, v): return f'<div class="op"><span class="k">{k}</span>{v}</div>'
CFG = ('<div class="cfg">'
  '<div class="col"><h2>Idiomas</h2>'
  + op('Áudio preferido', order('Japonês', 'Português', 'Inglês'))
  + op('Legenda preferida', order('Português', 'Inglês'))
  + '<h2>Imagem</h2>'
  + op('Qualidade de imagem', choice('Ligada', 'Desligada'))
  + op('Remover faixas de cor', choice('Ligado', 'Desligado'))
  + op('Decodificar pela placa', choice('Automático', 'Nunca'))
  + '</div><div class="col"><h2>Legenda</h2>'
  + op('Tamanho<small>SRT</small>', choice('Pequeno', 'Médio', 'Grande', act=1))
  + op('Posição', choice('Embaixo', 'Em cima'))
  + '<h2>Reprodução</h2>'
  + op('Próximo episódio automático', choice('Ligado · 10 s', 'Desligado'))
  + op('Retomar de onde parou', choice('Ligado', 'Desligado'))
  + '</div></div>')
page('7-config', 'frame-312.jpg',
     VEIL + CORNERS + ep() + CFG + controls(on='gear') + time('05:12') + prog('05:12'), CF_CSS)
