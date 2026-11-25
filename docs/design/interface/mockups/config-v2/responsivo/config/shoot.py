# Captures every page of build.py with headless Chrome (system google-chrome through Playwright),
# viewport at the real window size, device scale 1, under nice 19. For each page it measures, from the
# drawn boxes: the smallest text, text under the contract's floors, text outside the window, text or
# icons that overlap, and rows left out. Secondary text is dropped in the contract's order only while
# the control bar or the header do not fit.
import json
import os
import sys

from playwright.sync_api import sync_playwright

import build

D = build.D
AUDIT = r'''() => {
const W=innerWidth, H=innerHeight, out={outside:[], overlaps:[], floors:[], minText:1e9, minTextWhat:''};
const vis=e=>{for(let x=e;x;x=x.parentElement){const c=getComputedStyle(x); if(c.visibility==='hidden'||c.display==='none'||c.opacity==='0') return false;} return true;};
const items=[];
const tw=document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
while(tw.nextNode()){
  const n=tw.currentNode, t=n.textContent.trim(); if(!t) continue;
  const el=n.parentElement; if(el.closest('script,style')||!vis(el)) continue;
  const clip=el.closest('.cfg'); const cb=clip&&getComputedStyle(clip).overflow==='hidden'?clip.getBoundingClientRect():null;
  const rg=document.createRange(); rg.selectNodeContents(n);
  const fs=parseFloat(getComputedStyle(el).fontSize);
  if(fs<out.minText){out.minText=fs; out.minTextWhat=t.slice(0,40);}
  const prim=el.matches('.op .k,.op .v > span,.op .v .look,.kind span,.st .w,.st .w *,.ep .title,.ep .num,.secs span,.go');
  if(fs<14-0.01 || (prim && fs<18-0.01) || (el.matches('.el') && fs<32-0.01)) out.floors.push(t.slice(0,30)+' '+fs.toFixed(1));
  for(const x of rg.getClientRects()) if(x.width>0&&x.height>0&&!(cb&&x.top>=cb.bottom)) items.push({el, t:t.slice(0,30), l:x.left, t0:x.top, r:x.right, b:x.bottom, kind:'text'});
}
for(const e of document.querySelectorAll('.ctl svg,.sw,.slider,.prog')){
  if(!vis(e)) continue; const x=e.getBoundingClientRect();
  const k=e.closest('.cfg'); if(k&&getComputedStyle(k).overflow==='hidden'&&x.top>=k.getBoundingClientRect().bottom) continue;  // scrolled out of the panel
  if(e.matches('.ctl svg') && x.width<20-0.01) out.floors.push('icon '+x.width.toFixed(1));
  items.push({el:e, t:e.className.baseVal!==undefined?'icon':e.className, l:x.left,t0:x.top,r:x.right,b:x.bottom, kind:'box'});
}
for(const e of document.querySelectorAll('.ctl .b')){ const x=e.getBoundingClientRect(); if(x.width<32-0.01||x.height<32-0.01) out.floors.push('target '+x.width.toFixed(1)); }
for(const i of items) if(i.l<-0.5||i.t0<-0.5||i.r>W+0.5||i.b>H+0.5) out.outside.push(i.t+` [${i.l.toFixed(0)},${i.t0.toFixed(0)},${i.r.toFixed(0)},${i.b.toFixed(0)}]`);
const tol=1.5;
for(let a=0;a<items.length;a++) for(let b=a+1;b<items.length;b++){
  const A=items[a], B=items[b]; if(A.el===B.el||A.el.contains(B.el)||B.el.contains(A.el)) continue;
  if(A.kind==='box'&&B.kind==='box'&&(A.el.closest('.prog')||B.el.closest('.prog'))) continue;
  const ix=Math.min(A.r,B.r)-Math.max(A.l,B.l), iy=Math.min(A.b,B.b)-Math.max(A.t0,B.t0);
  if(ix>tol&&iy>tol) out.overlaps.push(`${A.t} x ${B.t} (${ix.toFixed(0)}x${iy.toFixed(0)})`);
}
// text that runs past its column into the next one
for(const c of document.querySelectorAll('.cfg .col')){ const cr=c.getBoundingClientRect();
  for(const i of items) if(i.kind==='text' && c.contains(i.el) && i.r>cr.right+1) out.outside.push('past column: '+i.t+` (${(i.r-cr.right).toFixed(0)} px)`);}
out.cut=JSON.parse(document.body.dataset.cut||'[]');
// bar and header problems decide the drop level
out.barbad=out.overlaps.filter(s=>true).length>0 && [...document.querySelectorAll('.ctl,.time,.ep')].length>0;
return out;
}'''


def bar_or_header_bad(page):
    return page.evaluate(r'''() => {
const r=e=>e.getBoundingClientRect(), W=innerWidth, MIN=16;
const ctl=document.querySelector('.ctl'), ep=document.querySelector('.ep');
const kids=[...ctl.querySelectorAll('.b,.lab,.slider')].map(r);
for(const x of kids) if(x.left<0||x.right>W) return 'ctl outside';
const sides=[...ctl.querySelectorAll(':scope > .side')].map(r);
if(sides.length===2 && sides[1].left-sides[0].right<MIN) return 'sides touch';
const t=document.querySelector('.time');
if(document.body.classList.contains('r1')){
  const tl=Math.min(...[...t.children].map(e=>r(e).left));
  if(tl-r(ctl).right<MIN*2) return 'time touches ctl';
} else {
  const p=r(t.querySelector('.prog')); if(p.width<W*0.3) return 'progress too short';
}
const right=W-parseFloat(getComputedStyle(ep).left);
for(const x of [...ep.querySelectorAll('span')].map(r)) if(x.right>right+0.5) return 'header past edge';
return '';}''')


def main():
    results = {}
    prof = os.path.join(os.environ.get('SCRATCH', '/home/pedro/.cache/claude-tmp'), 'rpv-resp-chrome')
    with sync_playwright() as p:
        browser = p.chromium.launch(executable_path='/usr/bin/google-chrome', headless=True,
                                    args=['--disable-gpu', '--hide-scrollbars', '--force-device-scale-factor=1'])
        for screen in ('config', 'leg'):
            for w, h in build.REDO:
                ctx = browser.new_context(viewport={'width': w, 'height': h}, device_scale_factor=1)
                pg = ctx.new_page()

                def load(drop, panel):
                    g, name = build.write(screen, w, h, drop=drop, panel=panel)
                    pg.goto('file://' + os.path.join(D, name + '.html'))
                    pg.wait_for_function("document.body.dataset.ready==='1'")
                    return g, name, bar_or_header_bad(pg), len(pg.evaluate("JSON.parse(document.body.dataset.cut)"))

                # 1. drop secondary text, in order, until the bar and the header fit
                drop = 0
                while True:
                    g, name, bad, _ = load(drop, None)
                    if not bad or g.drop >= 4:
                        break
                    drop = g.drop + 1
                # 2. a panel that does not fit at its floors changes class: three columns, two, then one;
                #    with one column, the header's secondary text goes last
                modes = ('three', 'two', 'one')
                # contract v2: panels scroll instead of losing rows, so the redone sizes keep their class
                tries = [(g.panel, g.drop)]
                best = None
                for m, d in tries:
                    gg, nn, bb, cut = load(d, m)
                    if bb:
                        continue
                    if best is None or cut < best[0]:
                        best = (cut, m, d)
                    if cut == 0:
                        break
                g, name, bad, _ = load(best[2], best[1])
                a = pg.evaluate(AUDIT)
                a['drop'] = g.drop
                a['bar'] = bad
                a['class'] = g.cls + (' compact' if g.compact else '')
                a['panel'] = g.panel
                a['u'] = round(g.u, 4)
                pg.screenshot(path=os.path.join(D, name + '.png'))
                results[name] = a
                ctx.close()
                print(name, a['bar'], a['class'], a['panel'], 'drop', a['drop'], 'min', a['minText'], a['minTextWhat'],
                      '| floors', a['floors'][:6], '| out', a['outside'][:6], '| ovl', a['overlaps'][:6], '| cut', a['cut'])
        browser.close()
    path = os.path.join(D, 'audit.json')
    old = json.load(open(path)) if os.path.exists(path) else {}
    old.update(results)
    json.dump(old, open(path, 'w'), indent=1, ensure_ascii=False)


if __name__ == '__main__':
    main()
