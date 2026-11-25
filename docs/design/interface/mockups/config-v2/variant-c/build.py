# Variant C of the settings panel: modes first.
# Two large cumulative ladders (picture, motion) and a quiet list around them.
# The subtitle part opens as its own page on the same three column anchors:
#   180: the list of styles, drawn as large named looks (pick one), with the global subtitle rows under it
#   880: the fields of the active style
#  1670: empty, or the font list when the font field is open
# A sample line sits at the bottom of the picture, outside the panel, in the active style.
#
# Generates pt, en, zh, ja, dep, leg, fonte and copia (.html) next to this file.
# With --shot it also captures each page to .png with headless Chrome under nice 19.
import os
import shutil
import subprocess
import sys
import tempfile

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

L = {
 'pt': dict(
   html='pt-BR',
   ep=('', 'de 24'), title='Realidade', track='Português · Português',
   sec=('Idiomas', 'Imagem', 'Movimento', 'Legenda', 'Reprodução'),
   pic=('Original', 'Básica', 'Sem faixas', 'Restaurada', 'Redesenhada'),
   kind=('Automática', 'Anime', 'Filme'),
   mot=('Desligada', 'Leve', 'Câmera', 'Completa'),
   ui='Idioma da interface',
   audio=('Áudio preferido', ('Japonês', 'Português', 'Inglês')),
   subs=('Legenda preferida', ('Português', 'Inglês')),
   edge=('Ampliação de contorno', ('Ligada', 'Desligada')),
   hw=('Decodificar pela placa', ('Automático', 'Nunca')),
   pace=('Ritmo', ('Automático', 'Mais próximo')),
   drop=('Remover quadros repetidos', ('Automático', 'Desligado')),
   pos=('Posição', ('Embaixo', 'Em cima')),
   auto=('Próximo episódio automático', ('Ligado · 10 s', 'Desligado')),
   resume=('Retomar de onde parou', ('Ligado', 'Desligado')),
   # subtitle part
   style='Estilo',
   styles=('Padrão', 'Caixa preta', 'Amarelo', 'Meu anime'),
   new='Novo estilo',
   copy='Copiar da legenda do episódio',
   acts=('Duplicar', 'Renomear', 'Apagar'),
   apply=('Aplicar em legendas estilizadas', ('Ligado', 'Desligado')),
   font='Fonte',
   weight=('Peso', ('Normal', 'Negrito')),
   italic=('Itálico', ('Ligado', 'Desligado')),
   ssize=('Tamanho', ('Pequeno', 'Médio', 'Grande')),
   color='Cor',
   outline=('Contorno', ('Nenhum', 'Fino', 'Grosso')),
   shadow=('Sombra', ('Nenhuma', 'Suave', 'Forte')),
   bg=('Fundo', ('Nenhum', 'Caixa')),
   opacity='Opacidade',
   sample='Ninguém sabe o que existe além desta estrada.'),
 'en': dict(
   html='en',
   ep=('', 'of 24'), title='Reality', track='Portuguese · Portuguese',
   sec=('Languages', 'Picture', 'Motion', 'Subtitles', 'Playback'),
   pic=('Original', 'Basic', 'Debanded', 'Restored', 'Redrawn'),
   kind=('Auto', 'Anime', 'Film'),
   mot=('Off', 'Light', 'Camera', 'Full'),
   ui='Interface language',
   audio=('Preferred audio', ('Japanese', 'Portuguese', 'English')),
   subs=('Preferred subtitles', ('Portuguese', 'English')),
   edge=('Edge upscaling', ('On', 'Off')),
   hw=('Hardware decoding', ('Auto', 'Never')),
   pace=('Frame pacing', ('Auto', 'Nearest')),
   drop=('Drop repeated frames', ('Auto', 'Off')),
   pos=('Position', ('Bottom', 'Top')),
   auto=('Autoplay next episode', ('On · 10 s', 'Off')),
   resume=('Resume where you left off', ('On', 'Off')),
   style='Style',
   styles=('Default', 'Black box', 'Yellow', 'My anime'),
   new='New style',
   copy="Copy from this episode's subtitles",
   acts=('Duplicate', 'Rename', 'Delete'),
   apply=('Apply to styled subtitles', ('On', 'Off')),
   font='Font',
   weight=('Weight', ('Regular', 'Bold')),
   italic=('Italic', ('On', 'Off')),
   ssize=('Size', ('Small', 'Medium', 'Large')),
   color='Color',
   outline=('Outline', ('None', 'Thin', 'Thick')),
   shadow=('Shadow', ('None', 'Soft', 'Strong')),
   bg=('Background', ('None', 'Box')),
   opacity='Opacity',
   sample='No one knows what lies beyond this road.'),
 'zh': dict(
   html='zh-Hans',
   ep=('第', '集 · 共 24 集'), title='现实', track='葡萄牙语 · 葡萄牙语',
   sec=('语言', '画面', '运动', '字幕', '播放'),
   pic=('原始', '基础', '去色带', '修复', '重绘'),
   kind=('自动', '动画', '电影'),
   mot=('关', '轻度', '运镜', '完整'),
   ui='界面语言',
   audio=('首选音频', ('日语', '葡萄牙语', '英语')),
   subs=('首选字幕', ('葡萄牙语', '英语')),
   edge=('边缘放大', ('开', '关')),
   hw=('硬件解码', ('自动', '从不')),
   pace=('显示同步', ('自动', '最近帧')),
   drop=('去除重复帧', ('自动', '关')),
   pos=('位置', ('底部', '顶部')),
   auto=('自动播放下一集', ('开 · 10 秒', '关')),
   resume=('从上次位置继续', ('开', '关')),
   style='样式',
   styles=('默认', '黑底', '黄色', '我的动画'),
   new='新建样式',
   copy='复制本集字幕样式',
   acts=('复制', '重命名', '删除'),
   apply=('同时应用于特效字幕', ('开', '关')),
   font='字体',
   weight=('粗细', ('常规', '粗体')),
   italic=('斜体', ('开', '关')),
   ssize=('大小', ('小', '中', '大')),
   color='颜色',
   outline=('描边', ('无', '细', '粗')),
   shadow=('阴影', ('无', '柔和', '强')),
   bg=('背景', ('无', '底框')),
   opacity='不透明度',
   sample='没有人知道这条路的尽头是什么。'),
 'ja': dict(
   html='ja',
   ep=('第', '話・全24話'), title='現実', track='ポルトガル語 · ポルトガル語',
   sec=('言語', '映像', '動き', '字幕', '再生'),
   pic=('オリジナル', '基本', 'バンディング除去', '修復', '超解像'),
   kind=('自動', 'アニメ', '映画'),
   mot=('オフ', '軽め', 'カメラワーク', '完全'),
   ui='表示言語',
   audio=('優先する音声言語', ('日本語', 'ポルトガル語', '英語')),
   subs=('優先する字幕言語', ('ポルトガル語', '英語')),
   edge=('エッジ適応拡大', ('オン', 'オフ')),
   hw=('ハードウェアデコード', ('自動', '使用しない')),
   pace=('フレームペーシング', ('自動', '最近傍')),
   drop=('逆テレシネ', ('自動', 'オフ')),
   pos=('位置', ('下', '上')),
   auto=('次のエピソードを自動再生', ('オン · 10 秒', 'オフ')),
   resume=('続きから再生', ('オン', 'オフ')),
   style='スタイル',
   styles=('標準', '黒背景', '黄色', 'マイアニメ'),
   new='新規スタイル',
   copy='この話の字幕スタイルをコピー',
   acts=('複製', '名前を変更', '削除'),
   apply=('スタイル付き字幕にも適用', ('オン', 'オフ')),
   font='フォント',
   weight=('太さ', ('標準', '太字')),
   italic=('斜体', ('オン', 'オフ')),
   ssize=('サイズ', ('小', '中', '大')),
   color='色',
   outline=('縁取り', ('なし', '細', '太')),
   shadow=('影', ('なし', '弱め', '強め')),
   bg=('背景', ('なし', 'ボックス')),
   opacity='不透明度',
   sample='この道の先に、何があるのか。'),
}
# Each endonym in its own script and face.
ENDONYMS = (('Português', None), ('English', None), ('简体中文', 'zh-Hans'), ('日本語', 'ja'))
UI_INDEX = {'pt': 0, 'en': 1, 'zh': 2, 'ja': 3}

# Swatches: white, light yellow, light cyan, light green, light grey, black.
SWATCHES = ('#ffffff', '#fff1a0', '#a9ecf6', '#bdf0a9', '#c9c9c9', '#000000')

# Installed families for the font list (fc-list), each loaded with local() by its full and PostScript name.
FAMILIES = (
  ('Atkinson Hyperlegible', ('Atkinson Hyperlegible Regular', 'AtkinsonHyperlegible-Regular')),
  ('Comfortaa', ('Comfortaa Regular', 'Comfortaa-Regular')),
  ('Inter', ('Inter Regular', 'Inter-Regular')),
  ('Lato', ('Lato Regular', 'Lato-Regular')),
  ('Montserrat', ('Montserrat Regular', 'Montserrat-Regular')),
  ('Noto Sans', ('Noto Sans Regular', 'NotoSans-Regular')),
  ('Noto Sans CJK JP', ('Noto Sans CJK JP Regular', 'NotoSansCJKjp-Regular')),
  ('Open Sans', ('Open Sans', 'OpenSans')),
  ('Oswald', ('Oswald Regular', 'Oswald-Regular')),
  ('Source Serif 4', ('Source Serif 4', 'SourceSerif4-Regular')),
)


def local(names):
    return ','.join(f'local("{n}")' for n in names)


FAMILY_FACES = ''.join(
    f'@font-face{{font-family:"rpvf{i}";src:{local(n)};font-display:block}}\n' for i, (_, n) in enumerate(FAMILIES))

# Faces of the subtitle looks. Noto Sans is variable: one local() face spans the weight axis, so Negrito is real.
SUB_FACES = (
  '@font-face{font-family:"rpv-sub";src:local("Noto Sans Regular"),local("NotoSans-Regular");font-weight:100 900;font-display:block}\n'
  # CJK named instances do not vary by weight through local(): one face per weight
  '@font-face{font-family:"rpv-sub-ja";src:local("Noto Sans CJK JP Regular"),local("NotoSansCJKjp-Regular");font-weight:400;font-display:block}\n'
  '@font-face{font-family:"rpv-sub-ja";src:local("Noto Sans CJK JP Bold"),local("NotoSansCJKjp-Bold");font-weight:700;font-display:block}\n'
  '@font-face{font-family:"rpv-sub-sc";src:local("Noto Sans CJK SC Regular"),local("NotoSansCJKsc-Regular");font-weight:400;font-display:block}\n'
  '@font-face{font-family:"rpv-sub-sc";src:local("Noto Sans CJK SC Bold"),local("NotoSansCJKsc-Bold");font-weight:700;font-display:block}\n'
  # the look copied from the episode's styled subtitles: Open Sans Bold, Lato Bold if Open Sans is missing
  '@font-face{font-family:"rpv-copy";src:local("Open Sans Bold"),local("OpenSans-Bold"),local("Lato Bold"),local("Lato-Bold");font-weight:700;font-display:block}\n')


def outline(px, color='#000'):
    """A thin outline drawn as a ring of shadows (the engine's outline, not a CSS stroke)."""
    pts = []
    for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1), (.7, .7), (-.7, .7), (.7, -.7), (-.7, -.7)):
        pts.append(f'{dx * px:.1f}px {dy * px:.1f}px 0 {color}')
    return ','.join(pts)


def ring(r, color, ox=0.0, oy=0.0):
    """A thick outline in em: sixteen offsets on the rim and eight halfway, so it does not scallop."""
    import math
    pts = []
    for n, rr in ((16, r), (8, r / 2)):
        for k in range(n):
            a = 2 * math.pi * k / n
            pts.append(f'{ox + rr * math.cos(a):.3f}em {oy + rr * math.sin(a):.3f}em 0 {color}')
    return ','.join(pts)


SOFT = '0 4px 12px rgba(0,0,0,.55)'
# Sombra Forte: a hard copy of the outlined line, offset down-right, over a dark spread
STRONG = ring(.055, '#05060a', .045, .06) + ',0 .08em .2em rgba(0,0,0,.7)'

CSS = f'''
@font-face{{font-family:"Newsreader";src:url({FONTS}/Newsreader-VF.ttf) format("truetype");font-weight:200 800;font-style:normal;font-display:block}}
@font-face{{font-family:"Newsreader";src:url({FONTS}/Newsreader-Italic-VF.ttf) format("truetype");font-weight:200 800;font-style:italic;font-display:block}}
{SUB_FACES}
body{{font-family:"Newsreader","Noto Serif CJK SC",serif}}
html:lang(ja) body{{font-family:"Newsreader","Noto Serif CJK JP",serif}}
[lang="ja"]{{font-family:"Newsreader","Noto Serif CJK JP",serif}}
[lang="zh-Hans"]{{font-family:"Newsreader","Noto Serif CJK SC",serif}}
.ep .pre{{font-size:26px;color:var(--soft);margin-right:-10px;white-space:nowrap}}

/* the panel starts at the same height in every capture, so headings never jump between states */
.cfg{{position:absolute;left:180px;right:180px;top:318px;display:grid;
  grid-template-columns:600px 690px 1fr;column-gap:100px;align-items:start}}
.cfg h2{{font-size:36px;font-style:italic;font-weight:400;color:var(--dim);margin:0 0 18px 2px;line-height:1.2}}
.cfg .col > h2:not(:first-child){{margin-top:58px}}

/* ladder: a track on the left, filled up to the chosen step; every step above it is included.
   Three states, the same rule in every capture:
   passed  = soft text, solid small dot on the white track
   active  = white text, large white dot
   ahead   = faint text, hollow small ring on a grey track */
.lad{{position:relative;margin:0 0 30px 0}}
.st{{position:relative;padding-left:60px;color:rgba(255,255,255,.40)}}
.st .w{{display:block;font-size:58px;line-height:84px;font-weight:360;font-variation-settings:"opsz" 72;white-space:nowrap}}
.st::before{{content:"";position:absolute;left:16px;width:4px;top:-42px;height:84px;background:var(--track)}}
.st:first-child::before{{display:none}}
.st::after{{content:"";position:absolute;left:11px;top:35px;width:14px;height:14px;border-radius:50%;box-sizing:border-box;
  border:2px solid rgba(255,255,255,.42);background:rgba(10,10,14,.9);z-index:1}}
.st.inc{{color:var(--soft)}}
.st.inc::before,.st.act::before{{background:var(--w)}}
.st.inc::after{{background:var(--w);border-color:var(--w)}}
.st.act{{color:var(--w)}}
.st.act::after{{left:7px;top:31px;width:22px;height:22px;background:var(--w);border:0}}
.st.off{{color:rgba(255,255,255,.26)}}
.st.off .w{{text-decoration:line-through;text-decoration-thickness:3px;text-decoration-color:rgba(255,255,255,.66)}}
.st.off::before{{background:repeating-linear-gradient(180deg,rgba(255,255,255,.26) 0 8px,transparent 8px 16px)}}
.st.off::after{{display:none}}

/* small choice rows. The dot of the active item sits inline and is lifted by vertical-align,
   so the text baseline of the active item is the same as its neighbours in every script */
.kind{{display:flex;align-items:baseline;gap:34px;font-size:32px;line-height:1;margin:0 0 6px 0;white-space:nowrap}}
.kind span{{color:var(--faint)}}
.kind span.on{{color:var(--w)}}
.dot::before,.kind span.on::before,.op .v span.on::before{{content:"";display:inline-block;border-radius:50%;background:currentColor;
  width:var(--d);height:var(--d);margin-right:calc(var(--d) + 2px);vertical-align:var(--dy)}}
.kind{{--d:11px;--dy:.06em}}
.op .v{{--d:9px;--dy:.07em}}

.op{{display:flex;flex-wrap:wrap;row-gap:8px;align-items:baseline;justify-content:space-between;column-gap:30px;padding:17px 0;border-top:1px solid rgba(255,255,255,.16)}}
.op .k{{font-size:31px;font-weight:400;line-height:1.15;color:var(--dim);white-space:nowrap}}
.op .v{{display:flex;align-items:baseline;gap:26px;font-size:27px;white-space:nowrap}}
.op .v span{{color:var(--faint)}}
.op .v span.on{{color:var(--w)}}
.op .v.ord span{{color:var(--dim)}}
.op .v.ord sup{{font-size:18px;color:var(--soft);margin-right:6px;position:relative;top:-8px;vertical-align:baseline}}
.op.na .v span,.op.na .v span.on{{color:rgba(255,255,255,.24)}}
.op.na .k{{color:var(--faint)}}
/* a row whose choices do not fit beside the name wraps them to a second line, flush right */
.op > .v,.op > .sws{{margin-left:auto}}

/* a row that opens: its value in white and a thin chevron */
.op .v .go{{color:var(--w)}}
.op .v i.chev{{font-style:normal;color:var(--faint);font-size:30px;margin-left:-10px}}

/* subtitle looks, as the engine would draw them */
.look{{font-family:"rpv-sub",sans-serif;font-synthesis:none;white-space:nowrap}}
:lang(ja) .look,.look:lang(ja){{font-family:"rpv-sub","rpv-sub-ja",sans-serif}}
:lang(zh) .look,.look:lang(zh){{font-family:"rpv-sub","rpv-sub-sc",sans-serif}}
span.look.padrao{{font-weight:400;color:#fff;text-shadow:{outline(2)},{SOFT}}}
span.look.caixa{{font-weight:400;color:#fff;background:rgba(0,0,0,.78);padding:0 .22em;-webkit-box-decoration-break:clone}}
span.look.amarelo{{font-weight:400;color:#ffe23d;text-shadow:{outline(2)},{SOFT}}}
span.look.anime{{font-weight:700;color:#fff1a0;text-shadow:{outline(2)},{SOFT}}}
span.look.copia{{font-family:"rpv-copy","rpv-sub",sans-serif;font-weight:700;color:#F4F1E6;text-shadow:{ring(.055, '#1B2440')},{STRONG}}}

/* the style list: large named looks, pick one (no track: styles do not include each other) */
.styles .st::before{{display:none}}
.styles .st .w{{font-size:50px}}
.styles .st .look{{opacity:.8}}
.styles .st.act .look{{opacity:1}}
.styles .kind{{margin-top:2px;color:var(--soft)}}
.styles .kind span{{color:var(--soft)}}
/* actions on the whole list sit at the column edge, under the dots, apart from the active style's own actions */
.lacts{{margin:-2px 0 36px 0}}
.lacts span{{color:var(--soft)}}
/* a row whose name is long wraps the name and keeps its choices on the first line */
.op.wk{{flex-wrap:nowrap}}
.op.wk .k{{white-space:normal;flex:0 1 auto;min-width:0}}
.op.wk > .v{{flex:none}}

/* swatches */
.sws{{display:flex;align-items:center;gap:18px;align-self:center;padding-right:8px}}
.sw{{display:block;width:30px;height:30px;border-radius:50%;box-shadow:inset 0 0 0 1.5px rgba(255,255,255,.38)}}
.sw.on{{box-shadow:inset 0 0 0 1.5px rgba(255,255,255,.38),0 0 0 5px rgba(8,8,12,.92),0 0 0 8px #fff}}
.op .sub{{flex-basis:100%;display:flex;justify-content:flex-end}}

/* font list */
.fams .fam{{display:flex;align-items:baseline;font-size:38px;line-height:66px;color:var(--soft);white-space:nowrap;--d:11px;--dy:.1em}}
.fams .fam.on{{color:var(--w)}}
.fams .fam::before{{content:"";display:inline-block;width:var(--d);height:var(--d);margin-right:22px;border-radius:50%;vertical-align:var(--dy)}}
.fams .fam.on::before{{background:var(--w)}}

/* focus moved right: what is behind steps back */
.back{{opacity:.42}}
.op.open .k{{color:var(--w)}}

/* the sample line. Size is the engine's (overlay.rs: picture height / 24 x size scale, Medio = 60 px at 1440).
   The engine puts the baseline at y = 1320 (a twelfth of the picture height over its foot), which touches
   the control bar while the panel is open, so the sample is drawn lifted clear of the bar: baseline y = 1250.
   The line-height-1 box ends 7 px under its baseline. */
.sample{{position:absolute;left:0;right:0;top:0;height:1257px;display:flex;align-items:flex-end;justify-content:center;font-size:60px;line-height:1.2}}
.sample .look{{display:inline-block;line-height:1}}
.dim.sub{{background:linear-gradient(180deg,rgba(6,6,9,.55) 0,rgba(6,6,9,.55) 1090px,rgba(6,6,9,.2) 1170px,rgba(6,6,9,.2) 1300px,rgba(6,6,9,.4) 1440px)}}

/* CJK: no italic; headings go upright, lighter and spaced to keep the same quiet rank */
:lang(zh) .cfg h2,:lang(ja) .cfg h2{{font-style:normal;font-size:31px;font-weight:300;letter-spacing:.24em;color:var(--soft)}}
:lang(zh) .st .w,:lang(ja) .st .w{{font-size:54px;font-weight:300;letter-spacing:.06em}}
:lang(zh) .st.off .w,:lang(ja) .st.off .w{{text-decoration:none;display:inline-block;position:relative}}
/* the CJK faces put line-through at the foot of the glyphs, so the strike is drawn through their middle */
:lang(zh) .st.off .w::after,:lang(ja) .st.off .w::after{{content:"";position:absolute;left:-6px;right:-6px;top:var(--sy,37%);height:4px;margin-top:-2px;background:rgba(255,255,255,.72)}}
:lang(zh) .op .k,:lang(ja) .op .k{{font-size:29px;font-weight:300;letter-spacing:.04em}}
:lang(zh) .op .v,:lang(ja) .op .v{{font-size:26px;font-weight:300;--dy:.2em}}
:lang(zh) .kind,:lang(ja) .kind{{font-size:30px;font-weight:300;--dy:.2em}}
:lang(zh) .ep .series,:lang(ja) .ep .series{{font-style:italic}}
:lang(zh) .ep .title,:lang(ja) .ep .title{{font-weight:300;letter-spacing:.06em}}
:lang(zh) .ctl .lab,:lang(ja) .ctl .lab{{font-weight:300}}
/* ja: the struck step reads a little stronger, under a thinner strike */
:lang(ja) .st.off{{color:rgba(255,255,255,.38)}}
:lang(ja) .st.off .w::after{{height:2px;margin-top:-1px;background:rgba(255,255,255,.6)}}
{FAMILY_FACES}'''


def controls(track):
    on = lambda k: f'<div class="on">{I[k]}</div>' if k == 'gear' else f'<div>{I[k]}</div>'
    return ('<div class="ctl">' + on('prev') + f'<div class="pp">{I["pause"]}</div>' + on('next')
            + '<div class="gap"></div>'
            + f'<div class="grp">{I["vol"]}<div class="slider"><i style="width:65%"></i></div><span class="lab">65</span></div>'
            + '<div class="gap"></div>'
            + f'<div class="grp">{on("tracks")}<span class="lab">{track}</span></div>'
            + on('info') + on('gear') + on('exitfs') + '</div>')


def ep(s):
    pre, of = s['ep']
    pre = f'<span class="pre">{pre}</span>' if pre else ''
    return (f'<div class="ep">{pre}<span class="num">18</span><span class="of">{of}</span>'
            f'<span class="stack"><span class="series">Bokurano</span><span class="title">{s["title"]}</span></span></div>')


TIME = '<div class="time"><span class="el">05:12</span><span class="du">/ 23:17</span></div>'
PROG = ('<div class="prog"><div class="played" style="width:22.334%"></div>'
        '<i class="cut" style="left:6.442%"></i><i class="cut" style="left:93.558%"></i></div>')


def ladder(steps, act, unavailable=(), sub=None):
    out = '<div class="lad">'
    for i, w in enumerate(steps):
        cls = 'off' if i in unavailable else 'act' if i == act else 'inc' if i < act else ''
        extra = sub if (i == act and sub) else ''
        out += f'<div class="st {cls}"><span class="w">{w}</span>{extra}</div>'
    return out + '</div>'


def span(text, cls='', lang=None):
    la = f' lang="{lang}"' if lang else ''
    return f'<span class="{cls}"{la}>{text}</span>'


def choice(opts, act=0):
    out = '<span class="v">'
    for i, o in enumerate(opts):
        text, lang = o if isinstance(o, tuple) else (o, None)
        out += span(text, 'on' if i == act else '', lang)
    return out + '</span>'


def order(opts):
    return '<span class="v ord">' + ''.join(f'<span><sup>{i + 1}</sup>{o}</span>' for i, o in enumerate(opts)) + '</span>'


def op(k, v, cls=''):
    return f'<div class="op {cls}"><span class="k">{k}</span>{v}</div>'


def swatches(act, extra=None):
    """The six swatches; a copied colour that is not one of them comes last."""
    cols = SWATCHES + ((extra,) if extra else ())
    return '<span class="sws">' + ''.join(
        f'<i class="sw{" on" if i == act else ""}" style="background:{c}"></i>' for i, c in enumerate(cols)) + '</span>'


LOOKS = ('padrao', 'caixa', 'amarelo', 'anime')


def style_row(s):
    """Closed subtitle block: the active style's name, drawn in its own look."""
    return op(s['style'], f'<span class="v"><span class="look anime" style="font-size:28px">{s["styles"][3]}</span>'
                          f'<i class="chev">›</i></span>')


def panel(lang, pic, mot):
    s = L[lang]
    neural = pic == 4
    kind = ('<div class="kind">' + ''.join(f'<span class="{"on" if i == 1 else ""}">{k}</span>'
                                            for i, k in enumerate(s['kind'])) + '</div>') if neural else None
    quality_off = pic == 0
    col1 = (f'<div class="col"><h2>{s["sec"][1]}</h2>'
            + ladder(s['pic'], pic, sub=kind)
            + op(s['edge'][0], choice(s['edge'][1], act=1), cls='na' if quality_off else '')
            + op(s['hw'][0], choice(s['hw'][1])) + '</div>')
    col2 = (f'<div class="col"><h2>{s["sec"][2]}</h2>'
            + ladder(s['mot'], mot, unavailable=(3,) if neural else ())
            + op(s['pace'][0], choice(s['pace'][1]))
            + op(s['drop'][0], choice(s['drop'][1])) + '</div>')
    col3 = (f'<div class="col"><h2>{s["sec"][0]}</h2>'
            + op(s['ui'], choice(ENDONYMS, act=UI_INDEX[lang]))
            + op(s['audio'][0], order(s['audio'][1]))
            + op(s['subs'][0], order(s['subs'][1]))
            + f'<h2>{s["sec"][3]}</h2>'
            + style_row(s)
            + op(s['pos'][0], choice(s['pos'][1]))
            + op(s['apply'][0], choice(s['apply'][1], act=1))
            + f'<h2>{s["sec"][4]}</h2>'
            + op(s['auto'][0], choice(s['auto'][1]))
            + op(s['resume'][0], choice(s['resume'][1])) + '</div>')
    return '<div class="cfg">' + col1 + col2 + col3 + '</div>'


# The active style's fields. Indices point into each row's choices; colours into the swatches.
MEU_ANIME = dict(look='anime', fam='Noto Sans', weight=1, italic=1, size=1, color=1, ocolor=5,
                 outline=1, shadow=1, bg=0)
# The look copied from the episode's styled subtitles: colours outside the six swatches come last, active.
BOKURANO = dict(look='copia', fam='Open Sans', weight=1, italic=1, size=2, color=6, extra='#F4F1E6', ocolor=6,
                oextra='#1B2440', outline=2, shadow=2, bg=0)
SIZE_SCALE = (0.8, 1.0, 1.25)  # settings.rs: Pequeno, Medio, Grande


def style_list(s, copied=False):
    """The named looks, the active one with its own actions; then the actions on the whole list."""
    names = list(zip(s['styles'], LOOKS)) + ([('Bokurano', 'copia')] if copied else [])
    active = len(names) - 1
    out = '<div class="lad styles">'
    for i, (name, look) in enumerate(names):
        act = i == active
        acts = ('<div class="kind">' + ''.join(f'<span>{a}</span>' for a in s['acts']) + '</div>') if act else ''
        out += f'<div class="st{" act" if act else ""}"><span class="w"><span class="look {look}">{name}</span></span>{acts}</div>'
    out += '</div>'
    out += f'<div class="kind lacts"><span>{s["new"]}</span><span>{s["copy"]}</span></div>'
    return out


def fields(s, st, font_open=False):
    """Fields of the active style."""
    b = ' back' if font_open else ''
    fi = next(i for i, (n, _) in enumerate(FAMILIES) if n == st['fam'])
    fam = f'<span class="v"><span class="go" style="font-family:rpvf{fi}">{st["fam"]}</span><i class="chev">›</i></span>'
    return (f'<div class="col"><h2 class="{b.strip()}">{s["style"]}</h2>'
            + op(s['font'], fam, cls='open' if font_open else '')
            + f'<div class="{b.strip()}">'
            + op(s['weight'][0], choice(s['weight'][1], act=st['weight']))
            + op(s['italic'][0], choice(s['italic'][1], act=st['italic']))
            + op(s['ssize'][0], choice(s['ssize'][1], act=st['size']))
            + op(s['color'], swatches(st['color'], st.get('extra')))
            + op(s['outline'][0], choice(s['outline'][1], act=st['outline'])
                 + f'<span class="sub">{swatches(st["ocolor"], st.get("oextra"))}</span>')
            + op(s['shadow'][0], choice(s['shadow'][1], act=st['shadow']))
            + op(s['bg'][0], choice(s['bg'][1], act=st['bg']))
            + '</div></div>')


def subtitle_panel(lang, font_open=False, copied=False):
    s = L[lang]
    st = BOKURANO if copied else MEU_ANIME
    b = ' back' if font_open else ''
    col1 = (f'<div class="col{b}"><h2>{s["sec"][3]}</h2>' + style_list(s, copied)
            + op(s['pos'][0], choice(s['pos'][1]))
            + op(s['apply'][0], choice(s['apply'][1], act=1), cls='wk')
            + '</div>')
    col2 = fields(s, st, font_open)
    if font_open:
        fams = ''.join(f'<div class="fam{" on" if n == st["fam"] else ""}" style="font-family:rpvf{i}">{n}</div>'
                       for i, (n, _) in enumerate(FAMILIES))
        col3 = f'<div class="col"><h2>{s["font"]}</h2><div class="fams">{fams}</div></div>'
    else:
        col3 = '<div class="col"></div>'
    # Medio keeps the base rule (60 px, baseline 1250). Other sizes scale it; the line-height-1 box of these
    # faces ends .112 em under the baseline, so the box foot moves with the size to keep the baseline at 1250.
    px = 60 * SIZE_SCALE[st['size']]
    size = '' if st['size'] == 1 else f' style="font-size:{px:g}px;height:{1250 + round(px * .112)}px"'
    sample = f'<div class="sample"{size}><span class="look {st["look"]}">{s["sample"]}</span></div>'
    return '<div class="cfg">' + col1 + col2 + col3 + '</div>' + sample


def page(name, lang, pic=4, mot=2, sub=None):
    s = L[lang]
    dim = '<div class="dim sub"></div>' if sub else '<div class="dim deep"></div>'
    content = (subtitle_panel(lang, font_open=(sub == 'font'), copied=(sub == 'copy')) if sub
               else panel(lang, pic, mot))
    body = (dim + '<div class="vig floor"></div><div class="vig tl"></div>'
            '<div class="vig bl"></div><div class="vig br"></div>'
            + ep(s) + content + controls(s['track']) + TIME + PROG)
    html = f'''<!doctype html>
<!-- Settings panel, variant C (modes first). Fonts: Newsreader (OFL), Noto Serif CJK SC/JP (OFL); subtitle looks and the font list use installed faces via local(). -->
<html lang="{s["html"]}"><head><meta charset="utf-8"><title>{name}</title>
<link rel="stylesheet" href="../../style.css">
<style>body{{background-image:url(../../../frames/frame-312.jpg)}}{CSS}</style></head>
<body>
{body}
</body></html>'''
    open(os.path.join(D, name + '.html'), 'w').write(html)


PAGES = ('pt', 'en', 'zh', 'ja', 'dep', 'leg', 'fonte', 'copia')


def build():
    page('pt', 'pt')
    page('en', 'en')
    page('zh', 'zh')
    page('ja', 'ja')
    page('dep', 'pt', pic=0, mot=3)
    page('leg', 'pt', sub='style')
    page('fonte', 'pt', sub='font')
    page('copia', 'pt', sub='copy')


def shoot(names):
    chrome = shutil.which('google-chrome') or shutil.which('google-chrome-stable')
    prof = tempfile.mkdtemp(prefix='rpv-variant-c-chrome-')
    try:
        for n in names:
            subprocess.run(['nice', '-n', '19', 'timeout', '60', chrome, '--headless=new', '--disable-gpu',
                            '--hide-scrollbars', f'--user-data-dir={prof}', '--window-size=2560,1440',
                            '--virtual-time-budget=4000', f'--screenshot={os.path.join(D, n + ".png")}',
                            f'file://{os.path.join(D, n + ".html")}'],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
    finally:
        shutil.rmtree(prof, ignore_errors=True)


if __name__ == '__main__':
    build()
    if '--shot' in sys.argv:
        shoot([a for a in sys.argv[1:] if a != '--shot'] or PAGES)
