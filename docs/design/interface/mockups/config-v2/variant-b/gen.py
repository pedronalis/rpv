"""Variant B of the settings panel: one section open at a time.

Writes next to this file:
  pt.html en.html zh.html ja.html  Picture open, one per language
  dep.html                         pt, Motion open
  leg.html                         pt, Subtitles open (style list, active style, sample line)
  fonte.html                       pt, Subtitles open with the font choice replacing the fields
  copia.html                       pt, right after "Copiar da legenda do episódio": "Bokurano" active

`python3 gen.py --shoot` also captures every page to a PNG (headless Chrome, nice 19).
`python3 gen.py --preview DIR` writes every section in every language to DIR
(absolute asset paths) and captures them, for layout checks.
"""
import os
import subprocess
import sys
import tempfile

D = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(D, '../../../../../..'))
REL = {
    'css': '../../style.css',
    'frame': '../../../frames/frame-312.jpg',
    'fonts': '../../../../../../crates/rpv/assets/fonts/',
}
ABS = {
    'css': 'file://' + os.path.join(ROOT, 'docs/design/interface/mockups/style.css'),
    'frame': 'file://' + os.path.join(ROOT, 'docs/design/interface/frames/frame-312.jpg'),
    'fonts': 'file://' + os.path.join(ROOT, 'crates/rpv/assets/fonts/'),
}
# Private Chrome profile so parallel captures never share state.
CHROME_PROFILE = os.environ.get('RPV_MOCK_CHROME', os.path.join(tempfile.gettempdir(), 'rpv-mock-chrome-b'))
# Fallback for the installed-font faces. Set RPV_FONT_TEST=1 to make a missed local() obvious.
FONT_FALLBACK = 'monospace' if os.environ.get('RPV_FONT_TEST') else 'sans-serif'

TOTAL = 23 * 60 + 17
CUTS = [90, 21 * 60 + 47]

GEAR = ('M20.51 10.96 L21.34 6.20 L26.66 6.20 L27.49 10.96 L30.75 12.31 L34.71 9.53 L38.47 13.29 L35.69 17.25 '
        'L37.04 20.51 L41.80 21.34 L41.80 26.66 L37.04 27.49 L35.69 30.75 L38.47 34.71 L34.71 38.47 L30.75 35.69 '
        'L27.49 37.04 L26.66 41.80 L21.34 41.80 L20.51 37.04 L17.25 35.69 L13.29 38.47 L9.53 34.71 L12.31 30.75 '
        'L10.96 27.49 L6.20 26.66 L6.20 21.34 L10.96 20.51 L12.31 17.25 L9.53 13.29 L13.29 9.53 L17.25 12.31Z')
I = {
    'prev': '<svg viewBox="0 0 48 48"><path d="M13 12v24"/><path d="M35 12 18 24l17 12z"/></svg>',
    'pause': '<svg viewBox="0 0 48 48"><path d="M18 11v26M30 11v26"/></svg>',
    'next': '<svg viewBox="0 0 48 48"><path d="M35 12v24"/><path d="M13 12l17 12-17 12z"/></svg>',
    'vol': '<svg viewBox="0 0 48 48"><path d="M7 19h7l10-8v26l-10-8H7z"/><path d="M30.5 18.5q4.5 5.5 0 11"/><path d="M35 13.5q9.5 10.5 0 21"/></svg>',
    'tracks': '<svg viewBox="0 0 48 48"><rect x="6" y="11" width="36" height="26" rx="2"/><path d="M12 25h9M25 25h11M12 31h16M32 31h4"/></svg>',
    'info': '<svg viewBox="0 0 48 48"><circle cx="24" cy="24" r="17"/><path d="M24 22v11"/><circle cx="24" cy="16" r="1.3" fill="#fff" stroke="none"/></svg>',
    'gear': f'<svg viewBox="0 0 48 48"><path d="{GEAR}"/><circle cx="24" cy="24" r="5.5"/></svg>',
    'exitfs': '<svg viewBox="0 0 48 48"><path d="M18 8v10H8M30 8v10h10M18 40V30H8M30 40V30h10"/></svg>',
}

# ---------------------------------------------------------------- strings
# Each endonym in its own script and face (the JP face for 日本語, never SC).
ENDONYMS = [('pt-BR', 'Português'), ('en', 'English'), ('zh-Hans', '简体中文'), ('ja', '日本語')]

T = {
    'pt': dict(
        html='pt-BR', pre='', of='de 24', title='Realidade', track='Português · Português',
        sec=dict(img='Imagem', mot='Movimento', sub='Legenda', lang='Idiomas', play='Reprodução'),
        sum=dict(img='Rede neural: Anime', mot='Interpolação: Câmera', sub='Estilo: Meu anime',
                 lang='Áudio japonês · legenda em português', play='Próximo episódio em 10 s'),
        quality=('Qualidade de imagem', ['Ligada', 'Desligada']),
        restore=('Restauração', ['Completa', 'Só faixas', 'Desligada']),
        neural=('Rede neural', ['Desligada', 'Automática', 'Anime', 'Filme']),
        edge=('Ampliação de contorno', ['Ligada', 'Desligada']),
        hw=('Decodificar pela placa', ['Automático', 'Nunca']),
        interp=('Interpolação', ['Desligada', 'Leve', 'Câmera', 'Completa']),
        pacing=('Ritmo', ['Automático', 'Mais próximo']),
        dedup=('Remover quadros repetidos', ['Automático', 'Desligado']),
        pos=('Posição', ['Embaixo', 'Em cima']),
        ui='Idioma da interface',
        audio=('Áudio preferido', ['Japonês', 'Português', 'Inglês']),
        subs=('Legenda preferida', ['Português', 'Inglês']),
        auto=('Próximo episódio automático', ['Ligado · 10 s', 'Desligado']),
        resume=('Retomar de onde parou', ['Ligado', 'Desligado']),
        style=('Estilo', ['Padrão', 'Caixa preta', 'Amarelo', 'Meu anime']),
        acts=['Novo estilo', 'Duplicar', 'Renomear', 'Apagar'],
        copy='Copiar da legenda do episódio',
        font='Fonte',
        weight=('Peso', ['Normal', 'Negrito']),
        italic=('Itálico', ['Ligado', 'Desligado']),
        ssize=('Tamanho', ['Pequeno', 'Médio', 'Grande']),
        color='Cor',
        outline=('Contorno', ['Nenhum', 'Fino', 'Grosso']),
        shadow=('Sombra', ['Nenhuma', 'Suave', 'Forte']),
        bg=('Fundo', ['Nenhum', 'Caixa']),
        apply=('Aplicar em legendas estilizadas', ['Ligado', 'Desligado']),
        sample='Ninguém sabe o que existe além desta estrada.',
    ),
    'en': dict(
        html='en', pre='', of='of 24', title='Reality', track='Portuguese · Portuguese',
        sec=dict(img='Picture', mot='Motion', sub='Subtitles', lang='Languages', play='Playback'),
        sum=dict(img='Neural network: Anime', mot='Interpolation: Camera', sub='Style: My anime',
                 lang='Japanese audio · Portuguese subtitles', play='Next episode in 10 s'),
        quality=('Picture quality', ['On', 'Off']),
        restore=('Restoration', ['Full', 'Banding only', 'Off']),
        neural=('Neural network', ['Off', 'Auto', 'Anime', 'Film']),
        edge=('Edge upscaling', ['On', 'Off']),
        hw=('Hardware decoding', ['Auto', 'Never']),
        interp=('Interpolation', ['Off', 'Light', 'Camera', 'Full']),
        pacing=('Frame pacing', ['Auto', 'Nearest']),
        dedup=('Drop repeated frames', ['Auto', 'Off']),
        pos=('Position', ['Bottom', 'Top']),
        ui='Interface language',
        audio=('Preferred audio', ['Japanese', 'Portuguese', 'English']),
        subs=('Preferred subtitles', ['Portuguese', 'English']),
        auto=('Autoplay next episode', ['On · 10 s', 'Off']),
        resume=('Resume where you left off', ['On', 'Off']),
        style=('Style', ['Default', 'Black box', 'Yellow', 'My anime']),
        acts=['New style', 'Duplicate', 'Rename', 'Delete'],
        copy="Copy from this episode's subtitles",
        font='Font',
        weight=('Weight', ['Regular', 'Bold']),
        italic=('Italic', ['On', 'Off']),
        ssize=('Size', ['Small', 'Medium', 'Large']),
        color='Color',
        outline=('Outline', ['None', 'Thin', 'Thick']),
        shadow=('Shadow', ['None', 'Soft', 'Strong']),
        bg=('Background', ['None', 'Box']),
        apply=('Apply to styled subtitles', ['On', 'Off']),
        sample='No one knows what lies beyond this road.',
    ),
    'zh': dict(
        html='zh-Hans', pre='第', of='集 · 共 24 集', title='现实', track='葡萄牙语 · 葡萄牙语',
        sec=dict(img='画面', mot='运动', sub='字幕', lang='语言', play='播放'),
        sum=dict(img='神经网络：动画', mot='补帧：运镜', sub='样式：我的动画',
                 lang='日语音频 · 葡萄牙语字幕', play='10 秒后播放下一集'),
        quality=('画质增强', ['开', '关']),
        restore=('画面修复', ['完整', '仅去色带', '关']),
        neural=('神经网络', ['关', '自动', '动画', '电影']),
        edge=('边缘放大', ['开', '关']),
        hw=('硬件解码', ['自动', '从不']),
        interp=('补帧', ['关', '轻度', '运镜', '完整']),
        pacing=('显示同步', ['自动', '最近帧']),
        dedup=('去除重复帧', ['自动', '关']),
        pos=('位置', ['底部', '顶部']),
        ui='界面语言',
        audio=('首选音频', ['日语', '葡萄牙语', '英语']),
        subs=('首选字幕', ['葡萄牙语', '英语']),
        auto=('自动播放下一集', ['开 · 10 秒', '关']),
        resume=('从上次位置继续', ['开', '关']),
        style=('样式', ['默认', '黑底', '黄色', '我的动画']),
        acts=['新建样式', '复制', '重命名', '删除'],
        copy='复制本集字幕样式',
        font='字体',
        weight=('粗细', ['常规', '粗体']),
        italic=('斜体', ['开', '关']),
        ssize=('大小', ['小', '中', '大']),
        color='颜色',
        outline=('描边', ['无', '细', '粗']),
        shadow=('阴影', ['无', '柔和', '强']),
        bg=('背景', ['无', '底框']),
        apply=('同时应用于特效字幕', ['开', '关']),
        sample='没有人知道这条路的尽头是什么。',
    ),
    'ja': dict(
        html='ja', pre='第', of='話・全 24 話', title='現実', track='ポルトガル語・ポルトガル語',
        sec=dict(img='映像', mot='動き', sub='字幕', lang='言語', play='再生'),
        sum=dict(img='ニューラルネットワーク：アニメ', mot='フレーム補間：カメラワーク', sub='スタイル：マイアニメ',
                 lang='日本語音声・ポルトガル語字幕', play='10 秒後に次のエピソード'),
        quality=('高画質処理', ['オン', 'オフ']),
        restore=('映像修復', ['完全', 'バンディングのみ', 'オフ']),
        neural=('ニューラルネットワーク', ['オフ', '自動', 'アニメ', '映画']),
        edge=('エッジ適応拡大', ['オン', 'オフ']),
        hw=('ハードウェアデコード', ['自動', '使用しない']),
        interp=('フレーム補間', ['オフ', '軽め', 'カメラワーク', '完全']),
        pacing=('フレームペーシング', ['自動', '最近傍']),
        dedup=('逆テレシネ', ['自動', 'オフ']),
        pos=('位置', ['下', '上']),
        ui='表示言語',
        audio=('優先する音声言語', ['日本語', 'ポルトガル語', '英語']),
        subs=('優先する字幕言語', ['ポルトガル語', '英語']),
        auto=('次のエピソードを自動再生', ['オン · 10 秒', 'オフ']),
        resume=('続きから再生', ['オン', 'オフ']),
        style=('スタイル', ['標準', '黒背景', '黄色', 'マイアニメ']),
        acts=['新規スタイル', '複製', '名前を変更', '削除'],
        copy='この話の字幕スタイルをコピー',
        font='フォント',
        weight=('太さ', ['標準', '太字']),
        italic=('斜体', ['オン', 'オフ']),
        ssize=('サイズ', ['小', '中', '大']),
        color='色',
        outline=('縁取り', ['なし', '細', '太']),
        shadow=('影', ['なし', '弱め', '強め']),
        bg=('背景', ['なし', 'ボックス']),
        apply=('スタイル付き字幕にも適用', ['オン', 'オフ']),
        sample='この道の先に、何があるのか。',
    ),
}
UI_ACTIVE = {'pt': 0, 'en': 1, 'zh': 2, 'ja': 3}
ORDER = ['img', 'mot', 'sub', 'lang', 'play']
LANGS = ('pt', 'en', 'zh', 'ja')

# Colours of the subtitle style (swatches only, no names on screen).
TEXT_COLORS = ['#ffffff', '#fff2a8', '#b4f0ff', '#c4f5bc', '#c9c9c9', '#000000']
# Real installed families (fc-list), each drawn in its own face via local().
# (family as fc-list names it, local() full name, local() PostScript name)
FONTS = [
    ('Atkinson Hyperlegible', 'Atkinson Hyperlegible Regular', 'AtkinsonHyperlegible-Regular'),
    ('Comfortaa', 'Comfortaa Regular', 'Comfortaa-Regular'),
    ('Courier Prime', 'Courier Prime Regular', 'CourierPrime-Regular'),
    ('Lato', 'Lato Regular', 'Lato-Regular'),
    ('Literata', 'Literata Regular', 'Literata-Regular'),
    ('Montserrat', 'Montserrat Regular', 'Montserrat-Regular'),
    ('Noto Sans', 'Noto Sans Regular', 'NotoSans-Regular'),
    ('Noto Sans CJK JP', 'Noto Sans CJK JP Regular', 'NotoSansCJKjp-Regular'),
    ('Oswald', 'Oswald Regular', 'Oswald-Regular'),
    ('Roboto', 'Roboto', 'Roboto-Regular'),
]
ACTIVE_FONT = 'Noto Sans'

# The two drawn user styles. Indexes point into the choice lists above; an extra colour
# (one that is not a swatch) is appended to the swatch row, marked active.
MEU_ANIME = dict(font='Noto Sans', weight=1, italic=1, size=1, color=1, extra_color=None,
                 outline=1, outline_color=5, extra_outline=None, shadow=1, bg=0)
# Copied from the episode's styled subtitle (the action "Copiar da legenda do episódio").
BOKURANO = dict(font='Open Sans', weight=1, italic=1, size=2, color=6, extra_color='#F4F1E6',
                outline=2, outline_color=6, extra_outline='#1B2440', shadow=2, bg=0)
# Faces for the copied style (installed, not in the font list capture).
EXTRA_FACES = [('Open Sans', 'Open Sans', 'OpenSans', 'Open Sans Bold', 'OpenSans-Bold')]


# ---------------------------------------------------------------- pieces
def choice(opts, act, na=()):
    out = []
    for i, o in enumerate(opts):
        cls = 'act' if i == act else ('na' if i in na else '')
        out.append(f'<span class="{cls}">{o}</span>')
    return '<span class="v">' + ''.join(out) + '</span>'


def order(opts):
    return '<span class="v ord">' + ''.join(
        f'<span><sup>{i + 1}</sup>{o}</span>' for i, o in enumerate(opts)) + '</span>'


def op(label, v):
    return f'<div class="op"><span class="k">{label}</span>{v}</div>'


def swatches(colors, act):
    return '<span class="sw">' + ''.join(
        f'<i class="{"on" if i == act else ""}" style="background:{c}"></i>' for i, c in enumerate(colors)) + '</span>'


def rows(t, lang, sec):
    if sec == 'img':
        return (op(t['quality'][0], choice(t['quality'][1], 0))
                + '<div class="dep">'
                + op(t['restore'][0], choice(t['restore'][1], 0))
                + op(t['neural'][0], choice(t['neural'][1], 2))
                + op(t['edge'][0], choice(t['edge'][1], 1))
                + '</div>'
                + op(t['hw'][0], choice(t['hw'][1], 0)))
    if sec == 'mot':
        return (op(t['interp'][0], choice(t['interp'][1], 2, na=(3,)))
                + op(t['pacing'][0], choice(t['pacing'][1], 0))
                + op(t['dedup'][0], choice(t['dedup'][1], 0)))
    if sec == 'lang':
        ui = choice([f'<span lang="{l}">{n}</span>' for l, n in ENDONYMS], UI_ACTIVE[lang])
        return (op(t['ui'], ui)
                + op(t['audio'][0], order(t['audio'][1]))
                + op(t['subs'][0], order(t['subs'][1])))
    if sec == 'play':
        return (op(t['auto'][0], choice(t['auto'][1], 0))
                + op(t['resume'][0], choice(t['resume'][1], 0)))
    raise ValueError(sec)


def fo(label, cell):
    return f'<div class="fo"><span class="k">{label}</span><div class="c">{cell}</div></div>'


def style_fields(t, st):
    """The active style's fields; the font row opens the font list (the "›")."""
    colors = TEXT_COLORS + ([st['extra_color']] if st['extra_color'] else [])
    outlines = TEXT_COLORS + ([st['extra_outline']] if st['extra_outline'] else [])
    return (fo(t['font'], f'<span class="cur" style="font-family:{face(st["font"])}">{st["font"]}</span>'
                          '<span class="more">›</span>')
            + fo(t['weight'][0], choice(t['weight'][1], st['weight']))
            + fo(t['italic'][0], choice(t['italic'][1], st['italic']))
            + fo(t['ssize'][0], choice(t['ssize'][1], st['size']))
            + fo(t['color'], swatches(colors, st['color']))
            + fo(t['outline'][0], choice(t['outline'][1], st['outline']) + swatches(outlines, st['outline_color']))
            + fo(t['shadow'][0], choice(t['shadow'][1], st['shadow']))
            + fo(t['bg'][0], choice(t['bg'][1], st['bg'])))


def font_list(t):
    items = ''.join(
        f'<span class="{"act" if fam == ACTIVE_FONT else ""}" style="font-family:{face(fam)}">{fam}</span>'
        for fam, _, _ in FONTS)
    return f'<div class="fl"><span class="k">{t["font"]}</span><div class="v list">{items}</div></div>'


def sub_pane(t, font_open, copied=False):
    styles = t['style'][1] + (['Bokurano'] if copied else [])
    active = 4 if copied else 3
    names = ''.join(f'<span class="{"act" if i == active else ""}">{n}</span>' for i, n in enumerate(styles))
    acts = ''.join(f'<span>{a}</span>' for a in t['acts'])
    col_a = ('<div class="ca">'
             f'<div class="blk"><span class="k">{t["style"][0]}</span>'
             f'<div class="v list">{names}</div><div class="acts">{acts}</div>'
             f'<div class="acts"><span>{t["copy"]}</span></div></div>'
             f'<div class="blk"><span class="k">{t["pos"][0]}</span>{choice(t["pos"][1], 0)}</div>'
             f'<div class="blk sm"><span class="k">{t["apply"][0]}</span>{choice(t["apply"][1], 1)}</div>'
             '</div>')
    col_b = '<div class="cb">' + (font_list(t) if font_open
                                  else style_fields(t, BOKURANO if copied else MEU_ANIME)) + '</div>'
    return '<div class="pane sty">' + col_a + col_b + '</div>'


def index(t, open_sec):
    out = []
    for s in ORDER:
        if s == open_sec:
            out.append(f'<div class="sec open"><span class="n">{t["sec"][s]}</span><i class="mark"></i></div>')
        else:
            out.append(f'<div class="sec"><span class="n">{t["sec"][s]}</span>'
                       f'<span class="s">{t["sum"][s]}</span></div>')
    return '<nav class="idx">' + ''.join(out) + '</nav>'


def controls(t):
    def b(k, on=False):
        return f'<div class="{"on" if on else ""}">{I[k]}</div>'
    return ('<div class="ctl">' + b('prev') + f'<div class="pp">{I["pause"]}</div>' + b('next')
            + '<div class="gap"></div>'
            + f'<div class="grp">{I["vol"]}<div class="slider"><i style="width:65%"></i></div><span class="lab">65</span></div>'
            + '<div class="gap"></div>'
            + f'<div class="grp">{b("tracks")}<span class="lab">{t["track"]}</span></div>'
            + b('info') + b('gear', True) + b('exitfs') + '</div>')


def ep(t):
    pre = f'<span class="of pre">{t["pre"]}</span>' if t['pre'] else ''
    return (f'<div class="ep">{pre}<span class="num">18</span><span class="of">{t["of"]}</span>'
            f'<span class="stack"><span class="series">Bokurano</span><span class="title">{t["title"]}</span></span></div>')


def prog():
    p = (5 * 60 + 12) / TOTAL * 100
    cuts = ''.join(f'<i class="cut" style="left:{c / TOTAL * 100:.3f}%"></i>' for c in CUTS)
    return f'<div class="prog"><div class="played" style="width:{p:.3f}%"></div>{cuts}</div>'


def face(fam):
    return f'\'L {fam}\',{FONT_FALLBACK}'


def font_faces():
    out = [f'@font-face{{font-family:"L {fam}";src:local("{full}"),local("{ps}");font-weight:400;font-style:normal}}'
           for fam, full, ps in FONTS]
    # Sample line: "Meu anime" is Noto Sans Bold.
    out.append('@font-face{font-family:"L Noto Sans";src:local("Noto Sans Bold"),local("NotoSans-Bold");'
               'font-weight:700;font-style:normal}')
    out.append('@font-face{font-family:"L Noto Sans CJK JP";src:local("Noto Sans CJK JP Bold"),'
               'local("NotoSansCJKjp-Bold");font-weight:700;font-style:normal}')
    out.append('@font-face{font-family:"L Noto Sans CJK SC";src:local("Noto Sans CJK SC Bold"),'
               'local("NotoSansCJKsc-Bold");font-weight:700;font-style:normal}')
    for fam, full, ps, bfull, bps in EXTRA_FACES:
        out.append(f'@font-face{{font-family:"L {fam}";src:local("{full}"),local("{ps}");font-weight:400;font-style:normal}}')
        out.append(f'@font-face{{font-family:"L {fam}";src:local("{bfull}"),local("{bps}");font-weight:700;font-style:normal}}')
    return '\n'.join(out)


CSS = '''
@font-face{font-family:"Newsreader";src:url("{fonts}Newsreader-VF.ttf") format("truetype");font-weight:200 800;font-style:normal}
@font-face{font-family:"Newsreader";src:url("{fonts}Newsreader-Italic-VF.ttf") format("truetype");font-weight:200 800;font-style:italic}
body{font-family:"Newsreader","Noto Serif CJK SC",serif;font-synthesis:none}
html:lang(ja) body{font-family:"Newsreader","Noto Serif CJK JP",serif}
/* every script in its own face, whatever the page language */
[lang="zh-Hans"]{font-family:"Newsreader","Noto Serif CJK SC",serif}
[lang="ja"]{font-family:"Newsreader","Noto Serif CJK JP",serif}
[lang="pt-BR"],[lang="en"]{font-family:"Newsreader",serif}

/* ---------- panel: index on the left, the open section on the right ---------- */
.cfg{position:absolute;left:180px;right:180px;top:370px;display:grid;grid-template-columns:500px 1fr;column-gap:120px;align-items:start}

.idx .sec{position:relative;height:150px}
.idx .n{display:block;font-size:50px;font-style:italic;font-weight:400;line-height:1.1;color:var(--soft);white-space:nowrap}
.idx .s{display:block;margin-top:10px;font-size:30px;line-height:1.2;color:var(--faint);white-space:nowrap}
.idx .open .n{font-size:64px;color:var(--w);line-height:1;font-weight:420;font-variation-settings:"opsz" 72}
.idx .mark{position:absolute;left:2px;top:88px;width:40px;height:3px;background:var(--w)}

/* choices: the active one white with a dot, the rest faint */
.v{display:flex;align-items:baseline;gap:64px;font-size:40px;white-space:nowrap}
.v span{color:var(--faint);display:inline;position:relative}
.v span.act{color:var(--w)}
.v span.act::before{content:"";position:absolute;left:-29px;top:50%;margin-top:-12px;width:13px;height:13px;border-radius:50%;background:var(--w)}
.v span.na{color:rgba(255,255,255,.26);text-decoration:line-through;text-decoration-thickness:3px;text-decoration-color:rgba(255,255,255,.62)}
.v.ord span{color:var(--w);display:inline}
.v.ord sup{font-size:24px;color:var(--soft);margin-right:9px;vertical-align:baseline;position:relative;top:-12px}
.v span span{display:inline;color:inherit;position:static}
.ep .of.pre{margin-left:0;margin-right:-10px}

/* rows: the label column fits the section's longest label, capped, so short
   labels sit close to their choices; a label past the cap wraps */
.pane{padding-top:4px;justify-self:start;display:grid;grid-template-columns:fit-content(548px) max-content;column-gap:96px}
.op,.dep{grid-column:1/-1;display:grid;grid-template-columns:subgrid}
.op{align-items:baseline;padding:32px 0 30px;border-top:1px solid rgba(255,255,255,.16)}
.pane>.op:first-child{border-top:0;padding-top:6px}
.op .k{font-size:52px;font-weight:400;line-height:1.1;font-variation-settings:"opsz" 72}

/* rows that only work under the master switch hang from it */
.dep{position:relative;margin-left:64px}
.dep::before{content:"";position:absolute;left:-46px;top:-2px;bottom:52px;width:2px;background:rgba(255,255,255,.34)}

/* ---------- Subtitles: the section's own rows on the left, the active style's fields on the right ---------- */
.pane.sty{display:grid;grid-template-columns:580px max-content;column-gap:150px;padding-top:6px}
.ca .blk{margin-bottom:46px}
.ca .k{display:block;font-size:52px;line-height:1.1;font-variation-settings:"opsz" 72;margin-bottom:14px}
.ca .v{margin-left:29px}
.ca .v.list{display:flex;flex-direction:column;gap:6px;line-height:1.25}
.ca .acts{display:flex;gap:32px;margin:18px 0 0 29px;font-size:30px;font-style:italic;color:var(--soft);white-space:nowrap}
.ca .acts + .acts{margin-top:10px}
/* a switch row at the fields' size, not a heading */
.ca .blk.sm .k{font-size:40px;line-height:1.15;font-variation-settings:"opsz" 48;white-space:nowrap;margin-bottom:10px}
.ca .blk.sm .v{font-size:34px;gap:56px}
.ca .blk.sm .v span.act::before{width:11px;height:11px;margin-top:-10px;left:-26px}

.cb{position:relative;padding-top:4px;align-self:start}
.cb::before{content:"";position:absolute;left:-76px;top:14px;bottom:24px;width:2px;background:rgba(255,255,255,.34)}
.fo{display:grid;grid-template-columns:262px max-content;align-items:baseline;padding:17px 0 16px;border-top:1px solid rgba(255,255,255,.14)}
.cb>.fo:first-child{border-top:0;padding-top:0}
.fo .k{font-size:40px;line-height:1.15;font-variation-settings:"opsz" 48}
.fo .c{padding-left:29px}
.fo .v{font-size:34px;gap:56px}
.fo .v span.act::before{width:11px;height:11px;margin-top:-10px;left:-26px}
.fo .cur{font-size:34px;color:var(--w)}
.fo .more{margin-left:26px;font-size:40px;line-height:1;color:var(--soft)}
.sw{display:flex;gap:26px;align-items:center;height:44px;transform:translateY(8px)}
.sw i{position:relative;width:40px;height:40px;border-radius:50%;box-shadow:inset 0 0 0 2px rgba(255,255,255,.55)}
.sw i.on{outline:3px solid var(--w);outline-offset:5px}
.fo .v + .sw{margin-top:22px;transform:none}

/* the font list replaces the fields; each family in its own face */
.fl .k{display:block;font-size:40px;line-height:1.15;margin-bottom:18px;font-variation-settings:"opsz" 48}
.fl .v.list{display:flex;flex-direction:column;gap:12px;font-size:38px;line-height:1.2;margin-left:29px}
.fl .v.list span{color:rgba(255,255,255,.58)}
.fl .v.list span.act{color:var(--w)}
.fl .v.list span.act::before{width:11px;height:11px;margin-top:-6px;left:-27px}

/* the live sample, in the real subtitle position, with the active style */
.sample{position:absolute;left:0;right:0;bottom:196px;text-align:center;white-space:nowrap;
  font-family:'L Noto Sans',{fallback};font-weight:700;font-size:62px;line-height:1.2;color:#fff2a8;
  -webkit-text-stroke:6px #000;paint-order:stroke fill;text-shadow:0 4px 14px rgba(0,0,0,.55)}
.sample:lang(ja){font-family:'L Noto Sans CJK JP',{fallback}}
.sample:lang(zh){font-family:'L Noto Sans CJK SC',{fallback}}
/* "Bokurano", copied from the episode: Open Sans Bold, Grande, warm white, thick navy outline, strong shadow */
.sample.bk{font-family:'L Open Sans',{fallback};font-size:74px;color:#F4F1E6;
  -webkit-text-stroke:12px #1B2440;text-shadow:4px 6px 3px rgba(0,0,0,.85)}

/* ---------- Chinese and Japanese: upright headings, same quiet rank ---------- */
:lang(zh) .idx .n,:lang(ja) .idx .n{font-style:normal;font-weight:300;font-size:44px;letter-spacing:.14em}
:lang(ja) .idx .n{letter-spacing:.1em}
:lang(zh) .idx .open .n,:lang(ja) .idx .open .n{font-weight:400;font-size:56px;letter-spacing:.12em}
:lang(zh) .idx .s,:lang(ja) .idx .s{font-weight:400;letter-spacing:.04em;color:rgba(255,255,255,.62)}
:lang(zh) .pane,:lang(ja) .pane{grid-template-columns:fit-content(680px) max-content}
:lang(zh) .op .k,:lang(ja) .op .k{font-size:48px;font-weight:400;letter-spacing:.06em;white-space:nowrap}
:lang(ja) .op .k{letter-spacing:.02em}
:lang(zh) .op .v,:lang(ja) .op .v{font-size:38px;font-weight:300;gap:84px}
:lang(ja) .op .v{gap:72px}
:lang(zh) .v span.act,:lang(ja) .v span.act{font-weight:400}
:lang(zh) .v span.act::before,:lang(ja) .v span.act::before{margin-top:-6px}
/* strike-through through the middle of the CJK glyphs, not at the Latin x-height */
:lang(zh) .v span.na,:lang(ja) .v span.na{text-decoration:none}
:lang(zh) .v span.na::after,:lang(ja) .v span.na::after{content:"";position:absolute;left:-4px;right:-4px;top:50%;margin-top:1px;height:3px;background:rgba(255,255,255,.62)}
:lang(zh) .ep .of,:lang(ja) .ep .of{font-size:26px}
:lang(zh) .ep .title,:lang(ja) .ep .title{font-size:42px;letter-spacing:.06em}
[lang="pt-BR"],[lang="en"]{letter-spacing:0}
'''


def page(path, lang, open_sec, P, font_open=False, copied=False):
    t = T[lang]
    css = CSS.replace('{fonts}', P['fonts']).replace('{fallback}', FONT_FALLBACK)
    pane = (sub_pane(t, font_open, copied) if open_sec == 'sub'
            else '<div class="pane">' + rows(t, lang, open_sec) + '</div>')
    sample = (f'<div class="sample{" bk" if copied else ""}" lang="{t["html"]}">{t["sample"]}</div>'
              if open_sec == 'sub' else '')
    body = ('<div class="dim deep"></div><div class="vig floor"></div><div class="vig tl"></div>'
            '<div class="vig bl"></div><div class="vig br"></div>'
            + ep(t)
            + '<div class="cfg">' + index(t, open_sec) + pane + '</div>'
            + sample
            + controls(t)
            + '<div class="time"><span class="el">05:12</span><span class="du">/ 23:17</span></div>'
            + prog())
    html = f'''<!doctype html>
<!-- Fonts: Newsreader (SIL OFL, from the player's assets); Noto Serif CJK SC/JP and the subtitle
     families (installed on the system, loaded with local()) -->
<html lang="{t['html']}"><head><meta charset="utf-8"><title>config v2 · B · {os.path.basename(path)[:-5]}</title>
<link rel="stylesheet" href="{P['css']}">
<style>body{{background-image:url({P['frame']})}}
{font_faces()}
{css}</style></head>
<body>
{body}
</body></html>'''
    with open(path, 'w', encoding='utf-8') as f:
        f.write(html)
    return path


def shoot(html_path):
    png = html_path[:-5] + '.png'
    subprocess.run(['nice', '-n', '19', 'google-chrome', '--headless=new', '--disable-gpu', '--hide-scrollbars',
                    '--force-device-scale-factor=1', '--window-size=2560,1440', f'--user-data-dir={CHROME_PROFILE}',
                    '--virtual-time-budget=4000', '--run-all-compositor-stages-before-draw',
                    f'--screenshot={png}', 'file://' + html_path],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return png


def main():
    pages = []
    for lang in LANGS:
        pages.append(page(os.path.join(D, f'{lang}.html'), lang, 'img', REL))
    pages.append(page(os.path.join(D, 'dep.html'), 'pt', 'mot', REL))
    pages.append(page(os.path.join(D, 'leg.html'), 'pt', 'sub', REL))
    pages.append(page(os.path.join(D, 'fonte.html'), 'pt', 'sub', REL, font_open=True))
    pages.append(page(os.path.join(D, 'copia.html'), 'pt', 'sub', REL, copied=True))
    if '--shoot' in sys.argv:
        # --only leg,copia captures just those pages
        only = sys.argv[sys.argv.index('--only') + 1].split(',') if '--only' in sys.argv else None
        for p in pages:
            if only is None or os.path.basename(p)[:-5] in only:
                print(shoot(p))
    if '--preview' in sys.argv:
        out = sys.argv[sys.argv.index('--preview') + 1]
        os.makedirs(out, exist_ok=True)
        for lang in LANGS:
            for s in ORDER:
                print(shoot(page(os.path.join(out, f'{lang}-{s}.html'), lang, s, ABS)))
            print(shoot(page(os.path.join(out, f'{lang}-fonte.html'), lang, 'sub', ABS, font_open=True)))


if __name__ == '__main__':
    main()
