"""Settings panel, variant A: every section visible at once.

Picture and Motion lead in a wide column at reading size; Languages,
Subtitles and Playback sit in a narrower column one step down.
Rows that depend on Picture quality hang from it on a hairline.

The panel's left edge is pinned to the screen edge used by the episode
number and the controls, so it does not move between languages.

Opening the subtitle style keeps the spread: the lead column dims in place
and Subtitles takes the whole right column. The style's fields hang from the
style list on the same hairline as the Picture dependents. A sample line is
drawn over the picture, in the real subtitle position, with the active style.

Run: python3 gen.py  (writes pt, en, zh, ja, dep, leg, fonte, copia .html here)
"""
import os

D = os.path.dirname(os.path.abspath(__file__))
FONTS = '../../../../../../crates/rpv/assets/fonts'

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

# Interface language endonyms, each in its own script and face.
ENDONYMS = ['<span class="lat">Português</span>', '<span class="lat">English</span>',
            '<span lang="zh-Hans" class="cjk">简体中文</span>', '<span lang="ja" class="cjk">日本語</span>']
UI_ON = {'pt': 0, 'en': 1, 'zh': 2, 'ja': 3}

MD = '<span class="md">·</span>'

T = {
    'pt': dict(
        lang='pt-BR', pre='', of='de 24', title='Realidade', track='Português · Português',
        s_pic='Imagem', s_mot='Movimento', s_lng='Idiomas', s_sub='Legenda', s_pla='Reprodução',
        quality=('Qualidade de imagem', ['Ligada', 'Desligada']),
        restore=('Restauração', ['Completa', 'Só faixas', 'Desligada']),
        neural=('Rede neural', ['Desligada', 'Automática', 'Anime', 'Filme']),
        edge=('Ampliação de contorno', ['Ligada', 'Desligada']),
        hw=('Decodificar pela placa', ['Automático', 'Nunca']),
        interp=('Interpolação', ['Desligada', 'Leve', 'Câmera', 'Completa']),
        pacing=('Ritmo', ['Automático', 'Mais próximo']),
        drop=('Remover quadros repetidos', ['Automático', 'Desligado']),
        ui='Idioma da interface', audio=('Áudio preferido', ['Japonês', 'Português', 'Inglês']),
        subs=('Legenda preferida', ['Português', 'Inglês']),
        style='Estilo', mine='Meu anime',
        styled=('Aplicar em legendas estilizadas', ['Ligado', 'Desligado']),
        pos=('Posição', ['Embaixo', 'Em cima']),
        auto=('Próximo episódio automático', ['Ligado · 10 s', 'Desligado']),
        resume=('Retomar de onde parou', ['Ligado', 'Desligado']),
    ),
    'en': dict(
        lang='en', pre='', of='of 24', title='Reality', track='Portuguese · Portuguese',
        s_pic='Picture', s_mot='Motion', s_lng='Languages', s_sub='Subtitles', s_pla='Playback',
        quality=('Picture quality', ['On', 'Off']),
        restore=('Restoration', ['Full', 'Banding only', 'Off']),
        neural=('Neural network', ['Off', 'Auto', 'Anime', 'Film']),
        edge=('Edge upscaling', ['On', 'Off']),
        hw=('Hardware decoding', ['Auto', 'Never']),
        interp=('Interpolation', ['Off', 'Light', 'Camera', 'Full']),
        pacing=('Frame pacing', ['Auto', 'Nearest']),
        drop=('Drop repeated frames', ['Auto', 'Off']),
        ui='Interface language', audio=('Preferred audio', ['Japanese', 'Portuguese', 'English']),
        subs=('Preferred subtitles', ['Portuguese', 'English']),
        style='Style', mine='My anime',
        styled=('Apply to styled subtitles', ['On', 'Off']),
        pos=('Position', ['Bottom', 'Top']),
        auto=('Autoplay next episode', ['On · 10 s', 'Off']),
        resume=('Resume where you left off', ['On', 'Off']),
    ),
    'zh': dict(
        lang='zh-Hans', pre='第', of=f'集 {MD} 共 24 集', title='现实', track=f'葡萄牙语 {MD} 葡萄牙语',
        s_pic='画面', s_mot='运动', s_lng='语言', s_sub='字幕', s_pla='播放',
        quality=('画质增强', ['开', '关']),
        restore=('画面修复', ['完整', '仅去色带', '关']),
        neural=('神经网络', ['关', '自动', '动画', '电影']),
        edge=('边缘放大', ['开', '关']),
        hw=('硬件解码', ['自动', '从不']),
        interp=('补帧', ['关', '轻度', '运镜', '完整']),
        pacing=('显示同步', ['自动', '最近帧']),
        drop=('去除重复帧', ['自动', '关']),
        ui='界面语言', audio=('首选音频', ['日语', '葡萄牙语', '英语']),
        subs=('首选字幕', ['葡萄牙语', '英语']),
        style='样式', mine='我的动画',
        styled=('同时应用于特效字幕', ['开', '关']),
        pos=('位置', ['底部', '顶部']),
        auto=('自动播放下一集', [f'开 {MD} 10 秒', '关']),
        resume=('从上次位置继续', ['开', '关']),
    ),
    'ja': dict(
        lang='ja', pre='第', of='話・全 24 話', title='現実', track=f'ポルトガル語 {MD} ポルトガル語',
        s_pic='映像', s_mot='動き', s_lng='言語', s_sub='字幕', s_pla='再生',
        quality=('高画質処理', ['オン', 'オフ']),
        restore=('映像修復', ['完全', 'バンディングのみ', 'オフ']),
        neural=('ニューラルネットワーク', ['オフ', '自動', 'アニメ', '映画']),
        edge=('エッジ適応拡大', ['オン', 'オフ']),
        hw=('ハードウェアデコード', ['自動', '使用しない']),
        interp=('フレーム補間', ['オフ', '軽め', 'カメラワーク', '完全']),
        pacing=('フレームペーシング', ['自動', '最近傍']),
        drop=('逆テレシネ', ['自動', 'オフ']),
        ui='表示言語', audio=('優先する音声言語', ['日本語', 'ポルトガル語', '英語']),
        subs=('優先する字幕言語', ['ポルトガル語', '英語']),
        style='スタイル', mine='マイアニメ',
        styled=('スタイル付き字幕にも適用', ['オン', 'オフ']),
        pos=('位置', ['下', '上']),
        auto=('次のエピソードを自動再生', [f'オン {MD} 10 秒', 'オフ']),
        resume=('続きから再生', ['オン', 'オフ']),
    ),
}

# The subtitle part is drawn in Portuguese only.
SUB = dict(
    styles=['Padrão', 'Caixa preta', 'Amarelo', 'Meu anime'],
    # two lines: the actions that make a new style, then the ones that act on the active style
    actions=[['Novo estilo', 'Copiar da legenda do episódio'], ['Duplicar', 'Renomear', 'Apagar']],
    font='Fonte',
    weight=('Peso', ['Normal', 'Negrito']),
    italic=('Itálico', ['Ligado', 'Desligado']),
    size=('Tamanho', ['Pequeno', 'Médio', 'Grande']),
    color='Cor',
    outline=('Contorno', ['Nenhum', 'Fino', 'Grosso']),
    shadow=('Sombra', ['Nenhuma', 'Suave', 'Forte']),
    back=('Fundo', ['Nenhum', 'Caixa']),
    sample='Ninguém sabe o que existe além desta estrada.',
)
# branco, amarelo claro, ciano claro, verde claro, cinza claro, preto
SWATCHES = ['#ffffff', '#fff1a3', '#aeeef4', '#bdf0b4', '#c9c9c9', '#000000']

# A drawn style: field values and the look of the sample line.
# color/outline are indexes into the swatch row, which may carry one extra copied colour.
MEU_ANIME = dict(
    styles=SUB['styles'], on=3, font='Noto Sans', weight=1, italic=1, size=1,
    colors=SWATCHES, color=1, outlines=SWATCHES, outline=1, outline_color=5, shadow=1, back=0,
    look=dict(size=58, stroke=6, shadow='0 3px 12px rgba(0,0,0,.70)'),
)
# copied from the episode's styled subtitle: pale warm white, thick deep navy outline, strong shadow
BOKURANO = dict(
    styles=SUB['styles'] + ['Bokurano'], on=4, font='Open Sans', weight=1, italic=1, size=2,
    colors=SWATCHES + ['#F4F1E6'], color=6, outlines=SWATCHES + ['#1B2440'], outline=2, outline_color=6,
    shadow=2, back=0,
    look=dict(size=68, stroke=11, shadow='0 4px 3px rgba(0,0,0,.85),0 6px 18px rgba(0,0,0,.80)'),
)

# Installed families (fc-list), each loaded with local() and drawn in its own face.
# (family, regular local() names, bold local() names)
FAMILIES = [
    ('Atkinson Hyperlegible', ['Atkinson Hyperlegible Regular', 'AtkinsonHyperlegible-Regular'], None),
    ('Comfortaa', ['Comfortaa Regular', 'Comfortaa-Regular'], None),
    ('Lato', ['Lato Regular', 'Lato-Regular'], None),
    ('Literata', ['Literata Regular', 'Literata-Regular'], None),
    ('Noto Sans', ['Noto Sans Regular', 'NotoSans-Regular'], ['Noto Sans Bold', 'NotoSans-Bold']),
    ('Noto Sans CJK JP', ['Noto Sans CJK JP Regular', 'NotoSansCJKjp-Regular'], None),
    ('Open Sans', ['Open Sans', 'OpenSans'], ['Open Sans Bold', 'OpenSans-Bold']),
    ('Oswald', ['Oswald Regular', 'Oswald-Regular'], None),
    ('Roboto', ['Roboto', 'Roboto-Regular'], None),
    ('Source Serif 4', ['Source Serif 4', 'SourceSerif4-Regular'], None),
]
CURRENT_FONT = 'Noto Sans'


def ff(name):
    return 'F-' + name.replace(' ', '')


def font_faces():
    out = []
    for fam, reg, bold in FAMILIES:
        src = ','.join(f'local("{n}")' for n in reg)
        out.append(f'@font-face{{font-family:"{ff(fam)}";src:{src};font-weight:400;font-display:block}}')
        if bold:
            src = ','.join(f'local("{n}")' for n in bold)
            out.append(f'@font-face{{font-family:"{ff(fam)}";src:{src};font-weight:700;font-display:block}}')
    return '\n'.join(out)


CSS = f'''
@font-face{{font-family:"Newsreader";src:url({FONTS}/Newsreader-VF.ttf) format("truetype");font-weight:200 800;font-style:normal;font-display:block}}
@font-face{{font-family:"Newsreader";src:url({FONTS}/Newsreader-Italic-VF.ttf) format("truetype");font-weight:200 800;font-style:italic;font-display:block}}
{font_faces()}
body{{background-image:url(../../../frames/frame-312.jpg);font-family:"Newsreader","Noto Serif CJK SC",serif}}
html[lang=ja] body{{font-family:"Newsreader","Noto Serif CJK JP",serif}}
[lang|=zh]{{font-family:"Newsreader","Noto Serif CJK SC",serif;font-synthesis:none}}
[lang=ja]{{font-family:"Newsreader","Noto Serif CJK JP",serif;font-synthesis:none}}

/* the left edge is the screen edge of the episode number and the controls, in every language */
.cfg{{position:absolute;left:var(--edge);top:292px;display:flex;align-items:flex-start;gap:112px}}
.col{{display:grid;grid-template-columns:max-content max-content;column-gap:60px;align-items:baseline}}
.col > h2{{grid-column:1 / -1;font-style:italic;font-weight:400;color:var(--dim);border-bottom:1px solid rgba(255,255,255,.18)}}
.k{{white-space:nowrap;font-weight:400;font-variation-settings:"opsz" 72}}
.v{{display:flex;align-items:baseline;white-space:nowrap}}
.v > span{{position:relative;color:var(--faint)}}
.v > span.on{{color:var(--w)}}
.v > span.on::before{{content:"";position:absolute;border-radius:50%;background:var(--w)}}
.v > span.one::before{{display:none}}
.go{{color:var(--faint);font-size:.9em}}
.v > .go{{margin-left:-18px}}

/* lead column: Picture and Motion */
.main > h2{{font-size:40px;padding:0 0 16px 2px;margin-bottom:10px}}
.main > h2.next{{margin-top:62px}}
.main .k{{font-size:48px;line-height:1.1;padding:17px 0}}
.main .k.master{{font-weight:480}}
.main .v{{font-size:35px;gap:42px}}
.main .v > span.on::before{{width:12px;height:12px;left:-24px;top:50%;margin-top:-4px}}
/* rows hanging from the master switch */
.main .k.dep{{position:relative;font-size:40px;color:var(--dim);padding:13px 0 13px 58px}}
.main .k.dep::before{{content:"";position:absolute;left:16px;top:0;bottom:0;width:2px;background:rgba(255,255,255,.42)}}
.main .k.dep.last::before{{bottom:50%}}
.main .k.dep.last::after{{content:"";position:absolute;left:16px;top:50%;width:22px;height:2px;margin-top:-1px;background:rgba(255,255,255,.42)}}
.main .v.dep{{font-size:32px}}
.main .k.after{{padding-top:26px}}

/* secondary column: Languages, Subtitles, Playback */
.side{{column-gap:48px}}
.side > h2{{font-size:32px;padding:0 0 12px 2px;margin-bottom:6px}}
.side > h2.next{{margin-top:50px}}
.side .k{{font-size:34px;line-height:1.15;padding:12px 0;color:var(--dim)}}
.side .v{{font-size:28px;gap:32px}}
.side .v > span.on::before{{width:9px;height:9px;left:-19px;top:50%;margin-top:-3px}}
.v.ord > span{{color:var(--w)}}
.v.ord sup{{font-size:19px;color:var(--soft);margin-right:7px;position:relative;top:-9px;vertical-align:baseline}}

/* a choice the engine cannot take right now */
.v > span.na{{color:rgba(255,255,255,.28);text-decoration:line-through;text-decoration-thickness:2px;text-decoration-color:rgba(255,255,255,.5)}}

/* dependent rows while the master is off: kept, remembered, not in effect */
.off .k.dep{{color:rgba(255,255,255,.30)}}
.off .k.dep::before,.off .k.dep.last::after{{background:rgba(255,255,255,.12)}}
.off .v.dep > span{{color:rgba(255,255,255,.18)}}
.off .v.dep > span.on{{color:rgba(255,255,255,.36)}}
.off .v.dep > span.on::before{{background:none;border:2px solid rgba(255,255,255,.40);box-sizing:border-box;width:13px;height:13px;margin-top:-5px}}

/* ---- subtitle style open: the lead column steps back in place, Subtitles takes the right column ---- */
.main.rest{{opacity:.12}}
.side.sub{{grid-template-columns:minmax(178px,max-content) max-content}}
.side.sub > h2{{color:var(--w)}}
.side .k.lead{{color:var(--w)}}
.side .v.act > span{{color:var(--soft);font-style:italic}}
.side .k.blank{{padding:0}}
.side .v.act{{font-size:26px;gap:34px;padding:0 0 10px}}
.side .v.act.first{{padding:0 0 12px}}
/* open column: a first choice that is active carries its dot on the value edge, not hung in the gutter */
.side.sub .v > span.on:first-child:not(.one){{padding-left:19px}}
.side.sub .v > span.on:first-child:not(.one)::before{{left:0}}
/* the active style's fields hang from the style list on the same hairline as the Picture dependents */
.side .k.dep{{position:relative;font-size:30px;padding:9px 0 9px 46px}}
.side .k.dep::before{{content:"";position:absolute;left:12px;top:0;bottom:0;width:2px;background:rgba(255,255,255,.42)}}
.side .k.dep.last::before{{bottom:50%}}
.side .k.dep.last::after{{content:"";position:absolute;left:12px;top:50%;width:20px;height:2px;margin-top:-1px;background:rgba(255,255,255,.42)}}
.side .k.dep.first{{margin-top:6px}}
.side .v.dep{{font-size:27px}}
.side .k.gap{{padding-top:30px}}
.side .wide{{grid-column:1 / -1;display:flex;align-items:baseline;gap:48px}}
.sw{{display:flex;align-items:center;gap:24px;height:30px}}
.sw > i{{display:block;width:28px;height:28px;border-radius:50%;box-shadow:inset 0 0 0 1px rgba(255,255,255,.38)}}
.sw > i.on{{outline:2px solid #fff;outline-offset:5px}}
.v.face > span.on{{color:var(--w)}}
/* the font list opens in place under Fonte, each family in its own face */
/* the open list is 7 px taller than the fields it replaces: give it back so Posição holds its place (checked: .k.gap top) */
.fl{{display:flex;flex-direction:column;align-items:flex-start;gap:0;margin-bottom:-7px}}
.fl > span{{position:relative;font-size:31px;line-height:1.1;padding:7px 0;color:var(--soft);white-space:nowrap}}
.fl > span.on{{color:var(--w)}}
.fl > span.on::before{{content:"";position:absolute;border-radius:50%;background:var(--w);width:9px;height:9px;left:-19px;top:50%;margin-top:-4px}}
.side .k.dep.open{{color:var(--w)}}

/* sample line: drawn over the picture, in the subtitle position, with the active style */
.dim.band{{background:linear-gradient(180deg,rgba(6,6,9,.55) 0,rgba(6,6,9,.55) 72%,rgba(6,6,9,.30) 84%,rgba(6,6,9,.40) 100%)}}
/* bottom-anchored like a real subtitle: a larger style grows upward; the look comes inline from the style */
.sample{{position:absolute;left:0;right:0;bottom:187.3px;text-align:center;white-space:nowrap;
  font-style:normal;line-height:1.15;paint-order:stroke fill}}
.sample span{{display:inline-block}}

/* CJK pages: upright headings at the same quiet rank, CJK a step smaller than Latin */
html.cjk .col > h2{{font-style:normal;color:var(--soft);letter-spacing:.24em}}
html.cjk .main > h2{{font-size:34px}}
html.cjk .side > h2{{font-size:28px}}
html.cjk .main .k{{font-size:44px}}
html.cjk .main .k.dep{{font-size:37px}}
html.cjk .main .v{{font-size:32px}}
html.cjk .main .v.dep{{font-size:30px}}
html.cjk .side .k{{font-size:31px}}
html.cjk .side .v{{font-size:26px}}
html.cjk .k,html.cjk .v{{letter-spacing:.04em}}
html.cjk .v .lat{{letter-spacing:0}}
html:not(.cjk) .v .cjk{{font-size:.93em;letter-spacing:.04em}}
.md{{position:relative;top:-.13em}}
html.cjk .ep .of{{margin-left:-6px}}
html.cjk .ep .pre{{font-size:26px;color:var(--soft);margin-right:-10px}}
html.cjk .ep .title{{font-size:40px}}
'''

CHECK = '''<script>
if (location.hash === '#check') document.fonts.ready.then(() => {
  const out = {fonts: [], overflow: [], boxes: {}, hits: []};
  document.fonts.forEach(f => out.fonts.push(f.family + ' ' + f.weight + ' ' + f.status));
  const b = s => { const e = document.querySelector(s); if (!e) return null; const r = e.getBoundingClientRect(); return [Math.round(r.left), Math.round(r.top), Math.round(r.right), Math.round(r.bottom)]; };
  for (const s of ['.ep', '.main', '.side', '.ctl', '.time', '.sample span', '.side .k.gap']) out.boxes[s] = b(s);
  // rightmost and lowest painted text of the panel
  let right = 0, bottom = 0;
  document.querySelectorAll('.cfg .k, .cfg .v, .cfg .v > span, .fl > span, .sw > i').forEach(e => { const r = e.getBoundingClientRect(); if (r.width) { right = Math.max(right, r.right); bottom = Math.max(bottom, r.bottom); } });
  out.boxes.panel_right = Math.round(right); out.boxes.panel_bottom = Math.round(bottom);
  const sm = document.querySelector('.sample span');
  if (sm) {
    const s = sm.getBoundingClientRect();
    for (const sel of ['.side', '.main', '.ctl', '.time']) { const r = document.querySelector(sel).getBoundingClientRect();
      if (!(s.right < r.left || s.left > r.right || s.bottom < r.top || s.top > r.bottom)) out.hits.push(sel); }
  }
  document.querySelectorAll('.k,.v').forEach(e => { if (e.scrollWidth > e.clientWidth + 1) out.overflow.push(e.textContent); });
  const p = document.createElement('pre'); p.id = 'chk'; p.textContent = JSON.stringify(out); document.body.appendChild(p);
});
</script>'''


def choice(opts, on, cls='', na=None):
    out = []
    for i, o in enumerate(opts):
        c = 'on' if i == on else ('na' if i == na else '')
        out.append(f'<span class="{c}">{o}</span>')
    return f'<span class="v {cls}">' + ''.join(out) + '</span>'


def order(opts):
    return '<span class="v ord">' + ''.join(f'<span><sup>{i + 1}</sup>{o}</span>' for i, o in enumerate(opts)) + '</span>'


def row(label, v, cls=''):
    return f'<span class="k {cls}">{label}</span>{v}'


def swatches(colors, active):
    return '<span class="sw">' + ''.join(
        f'<i class="{"on" if i == active else ""}" style="background:{c}"></i>' for i, c in enumerate(colors)) + '</span>'


def sample_style(st):
    lk = st['look']
    return (f"font-family:'{ff(st['font'])}';font-weight:{700 if st['weight'] else 400};font-size:{lk['size']}px;"
            f"color:{st['colors'][st['color']]};-webkit-text-stroke:{lk['stroke']}px {st['outlines'][st['outline_color']]};"
            f"text-shadow:{lk['shadow']}")


def main_col(t, quality_on, cls=''):
    q, r, n, e, h = t['quality'], t['restore'], t['neural'], t['edge'], t['hw']
    ip, pc, dr = t['interp'], t['pacing'], t['drop']
    # Full interpolation falls to Camera while the neural network runs;
    # with picture quality off the network is not running, so Full is free.
    na_full = 3 if quality_on else None
    return (f'<div class="col main{"" if quality_on else " off"}{cls}">'
            f'<h2>{t["s_pic"]}</h2>'
            + row(q[0], choice(q[1], 0 if quality_on else 1), 'master')
            + row(r[0], choice(r[1], 0, 'dep'), 'dep')
            + row(n[0], choice(n[1], 2, 'dep'), 'dep')
            + row(e[0], choice(e[1], 1, 'dep'), 'dep last')
            + row(h[0], choice(h[1], 0), 'after')
            + f'<h2 class="next">{t["s_mot"]}</h2>'
            + row(ip[0], choice(ip[1], 2, na=na_full))
            + row(pc[0], choice(pc[1], 0))
            + row(dr[0], choice(dr[1], 0))
            + '</div>')


def side_closed(t):
    return (f'<div class="col side"><h2>{t["s_lng"]}</h2>'
            + row(t['ui'], choice(ENDONYMS, UI_ON[t['key']]))
            + row(t['audio'][0], order(t['audio'][1]))
            + row(t['subs'][0], order(t['subs'][1]))
            + f'<h2 class="next">{t["s_sub"]}</h2>'
            + row(t['style'], f'<span class="v"><span class="on one">{t["mine"]}</span><span class="go">›</span></span>')
            + row(t['pos'][0], choice(t['pos'][1], 0))
            + row(t['styled'][0], choice(t['styled'][1], 1))
            + f'<h2 class="next">{t["s_pla"]}</h2>'
            + row(t['auto'][0], choice(t['auto'][1], 0))
            + row(t['resume'][0], choice(t['resume'][1], 0))
            + '</div>')


def side_style(t, st, font_open):
    s = SUB
    cur = f'<span class="on one" style="font-family:\'{ff(st["font"])}\'">{st["font"]}</span>'
    acts = s['actions']
    out = (f'<div class="col side sub"><h2>{t["s_sub"]}</h2>'
           + row(t['style'], choice(st['styles'], st['on']), 'lead')
           + ''.join(row('', f'<span class="v act{" first" if i < len(acts) - 1 else ""}">'
                         + ''.join(f'<span>{a}</span>' for a in line) + '</span>', 'blank')
                     for i, line in enumerate(acts)))
    if font_open:
        fl = ''.join(f'<span class="{"on" if f == st["font"] else ""}" style="font-family:\'{ff(f)}\'">{f}</span>'
                     for f, _, _ in FAMILIES)
        out += row(s['font'], f'<span class="v dep"><span class="fl">{fl}</span></span>', 'dep first last open')
    else:
        out += (row(s['font'], f'<span class="v dep face">{cur}<span class="go">›</span></span>', 'dep first')
                + row(s['weight'][0], choice(s['weight'][1], st['weight'], 'dep'), 'dep')
                + row(s['italic'][0], choice(s['italic'][1], st['italic'], 'dep'), 'dep')
                + row(s['size'][0], choice(s['size'][1], st['size'], 'dep'), 'dep')
                + row(s['color'], f'<span class="v dep">{swatches(st["colors"], st["color"])}</span>', 'dep')
                + row(s['outline'][0], choice(s['outline'][1], st['outline'], 'dep'), 'dep')
                # outline colour: its own line under Contorno, so the hairline runs unbroken
                + row('&nbsp;', f'<span class="v dep">{swatches(st["outlines"], st["outline_color"])}</span>', 'dep')
                + row(s['shadow'][0], choice(s['shadow'][1], st['shadow'], 'dep'), 'dep')
                + row(s['back'][0], choice(s['back'][1], st['back'], 'dep'), 'dep last'))
    # the long switch label spans the column so it does not widen the field keys
    # same order as the closed block: Posição, then the switch
    out += (row(t['pos'][0], choice(t['pos'][1], 0), 'gap')
            + f'<div class="wide">{row(t["styled"][0], choice(t["styled"][1], 1))}</div>'
            + '</div>')
    return out


def chrome(t):
    pre = f'<span class="of pre">{t["pre"]}</span>' if t['pre'] else ''
    ep = (f'<div class="ep">{pre}<span class="num">18</span><span class="of">{t["of"]}</span>'
          f'<span class="stack"><span class="series" lang="en">Bokurano</span><span class="title">{t["title"]}</span></span></div>')
    ctl = ('<div class="ctl">'
           f'<div>{I["prev"]}</div><div class="pp">{I["pause"]}</div><div>{I["next"]}</div>'
           '<div class="gap"></div>'
           f'<div class="grp">{I["vol"]}<div class="slider"><i style="width:65%"></i></div><span class="lab">65</span></div>'
           '<div class="gap"></div>'
           f'<div class="grp"><div>{I["tracks"]}</div><span class="lab">{t["track"]}</span></div>'
           f'<div>{I["info"]}</div><div class="on">{I["gear"]}</div><div>{I["exitfs"]}</div></div>')
    time = '<div class="time"><span class="el">05:12</span><span class="du">/ 23:17</span></div>'
    total = 23 * 60 + 17
    prog = (f'<div class="prog"><div class="played" style="width:{312 / total * 100:.3f}%"></div>'
            f'<i class="cut" style="left:{90 / total * 100:.3f}%"></i>'
            f'<i class="cut" style="left:{(21 * 60 + 47) / total * 100:.3f}%"></i></div>')
    return ep, ctl + time + prog


def page(name, key, quality_on=True, mode='closed'):
    t = dict(T[key], key=key)
    ep, bottom = chrome(t)
    dim = 'dim deep band' if mode != 'closed' else 'dim deep'
    corners = (f'<div class="{dim}"></div><div class="vig floor"></div><div class="vig tl"></div>'
               '<div class="vig bl"></div><div class="vig br"></div>')
    if mode == 'closed':
        cfg = f'<div class="cfg">{main_col(t, quality_on)}{side_closed(t)}</div>'
        sample = ''
    else:
        st = BOKURANO if mode == 'copia' else MEU_ANIME
        cfg = f'<div class="cfg">{main_col(t, quality_on, " rest")}{side_style(t, st, mode == "fonte")}</div>'
        sample = f'<div class="sample" lang="pt-BR" style="{sample_style(st)}"><span>{SUB["sample"]}</span></div>'
    cjk = ' class="cjk"' if key in ('zh', 'ja') else ''
    html = f'''<!doctype html>
<!-- Fonts: Newsreader (SIL OFL) from the player's assets; Noto Serif CJK SC/JP (SIL OFL) and the subtitle families installed system-wide -->
<html lang="{t['lang']}"{cjk}><head><meta charset="utf-8"><title>config v2 · A · {name}</title>
<link rel="stylesheet" href="../../style.css">
<style>{CSS}</style></head>
<body>
{corners}{ep}{cfg}{bottom}{sample}
{CHECK}
</body></html>'''
    with open(os.path.join(D, name + '.html'), 'w') as f:
        f.write(html)


page('pt', 'pt')
page('en', 'en')
page('zh', 'zh')
page('ja', 'ja')
page('dep', 'pt', quality_on=False)
page('leg', 'pt', mode='leg')
page('fonte', 'pt', mode='fonte')
page('copia', 'pt', mode='copia')
