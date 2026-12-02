# Info panel (key i), version 2: brief shared by three parallel designers

## What it is
rpv is Pedro's own Rust video player (anime and films, 2560x1440 at 165 Hz). Key i toggles a live
statistics overlay over the video, in the spirit of mpv's stats (mpv key I). Its job: let Pedro see
at a glance whether interpolation and restoration are REALLY running now, and why not when they are
off. Pedro rejected v1 (plain white text with black outline, mpv clone) with:
"poderia ser mais elaborado, mais premium e também deve ser responsivo ao idioma selecionado".

## Live data the panel can show (the engine already counts all of it)
- File name.
- Video: codec, bit depth, resolution, frame rate (e.g. H.264 8 bits · 1920×1080 · 23,976).
- Screen: resolution, refresh rate, SDR/HDR (2560×1440 · 165 Hz · SDR).
- Interpolation: chosen mode (Leve / Câmera / Completa), whether it is actually running, the reason
  when it is off, in-between pictures invented per second, late pictures.
- Restoration: network (anime / film), scale (1x / 2x), cost per frame in ms, keeping up or not,
  and a note when 2x gave up and fell back to 1x.
- Missed screen refreshes (count).
- A per-refresh history is available (each refresh is: source / invented / held / late / missed),
  and per-frame restoration cost history, so small graphs or timelines are possible.

## The three states to render (numbers from ../numbers.json)
1. All working: anime1080.mkv, H.264 8 bits 1920×1080 23,976; Câmera ON, 7 invented/s, 0 late;
   restoration anime 1x 3,7 ms keeping up; 0 missed.
2. Interpolation off: anime.mkv, H.264 10 bits 1280×720 23,976; Câmera OFF, reason "restoration 2x
   alongside"; 0 invented; restoration anime 2x 4,4 ms keeping up; 0 missed.
3. 2x gave up: same file; Câmera ON again, 7 invented/s; restoration anime 1x 1,8 ms; note "2x gave
   up: could not keep up"; 0 missed.
Plus state 1 again in English, Chinese and Japanese (UI languages: pt, en, zh, ja).

## Language
Every label follows the interface language. Reuse the wording that already exists in
crates/rpv/src/ui/text.rs (the Msg table: Leve/Light/轻度/軽め, Câmera/Camera/运镜/カメラワーク, etc.);
write new strings for the rest in all four languages, natural for a native reader, and list them in
your folder's strings.md (pt | en | zh | ja per row). Layout must not break with longer English or
denser CJK text. Numbers use the language's convention (pt: 23,976; en/zh/ja: 23.976).

## Hard constraints
- Pedro's chronic complaint: minimum text on screen. No help text, no legends explaining the
  interaction, no footers. Labels and values only; a state should read from form (colour, dot,
  dimming, chip), not from sentences. The off-reason is one short phrase.
- Premium means craft: hierarchy, spacing, restrained colour, real typographic scale, considered
  materials. Not more words.
- Must be implementable in the player's own renderer: read crates/rpv/src/ui/draw.rs, panels.rs,
  looks.rs, card.rs first. It draws rounded rectangles with gradients and masks, text (Newsreader
  from crates/rpv/assets/fonts plus the system CJK fallback, Noto Sans CJK), and icons (icons.rs).
  Use the same visual language as the player's existing panels (look at
  docs/design/interface/mockups/*.png and the frames under docs/design/interface/frames) so the
  overlay belongs to rpv. If you want something the renderer lacks (blur, a line graph), say so in
  notes.md with how hard it is; prefer what exists.
- Must stay readable over any picture (bright and dark scenes) and not cover too much of the video.
- Render with headless Chrome exactly like ../gen.py does (2560×1440, the clean frame
  ../0-quadro-limpo.png as background, the Newsreader font file). Use a temp Chrome profile outside
  the repo. Never open a browser or image viewer on Pedro's screen.
- Work only inside your own folder v2/variant-<x>/. Do not edit anything else. Do not commit.
- Before writing, look at real references of premium performance/stats overlays (mpv stats pages 1-4,
  RTSS/Afterburner, NVIDIA app overlay, Steam Deck performance overlay, madVR Ctrl+J, Apple's
  Metal HUD). Name the one you followed most closely in notes.md.

## Deliverables in v2/variant-<x>/
gen.py, the six PNGs named 1-funcionando.png 2-interp-desligada.png 3-2x-desistiu.png
4-en.png 5-zh.png 6-ja.png, strings.md, notes.md (≤10 lines: reference followed, renderer gaps).
Open every PNG yourself and check: no clipped text, CJK glyphs render (no tofu boxes), all four
languages fit, panel readable. Fix before finishing. Final reply: 3 lines max.
