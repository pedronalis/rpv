# Anime or film: calibration of the background scan's content verdict

`image-neural=auto` needs to know what a file is. The scan already decodes 6 keyframes (10% to
90% of the duration); on each one it measures two things on the luma shrunk to about 540 rows
(`rpv_image::content`), and the file verdict follows from the frames.

- `line`: share of samples that are a thin line: at least 20 levels off a flat background
  (range at most 4, means within 8) at two to four samples on both sides, horizontally or
  vertically. Inked outlines make many; photographed edges are blurred and sit on texture.
- `mid`: share of lit samples whose gradient (larger of right and down difference) is between
  2 and 24 levels. Texture and grain live there; drawn colour areas are flat or jump to an edge.
  Samples next to anything darker than 24 (letterbox, night) are not counted.

A frame **looks drawn** when `line >= 2e-4` and `mid <= 0.35`.

## Rule

- **anime**: at least two thirds of the measurable frames look drawn (and at least 3 frames).
- **film**: no frame looks drawn, median `line <= 1.5e-4` and median `mid >= 0.42`.
- **unknown**: everything else. Doubt is unknown: a network trained on anime damages live
  action, while unknown only means no network.

The thresholds were picked on this set, looking at the frontier of anime found against the
share of drawn-looking frames in live action (anime 2e-4/0.35: 13 of 36 at two thirds, the
live action that comes closest has 2 of 6 frames, so two frames of margin below the bar of 4 of 6).
Looser thresholds find more anime (for example 1.5e-4/0.45 finds 23 of 36) but then
live action reaches 4 of 6 frames, which is not acceptable. The film rule keeps the anime that
would pass the texture bound (Kino no Tabi, Patlabor, Yamato) out of film by its line bound
with a margin of 2x (their `line` is 3.1e-4 to 4.2e-4 against 1.5e-4).

## Result on 83 files of the library (read only; titles only, nothing of the library is stored)

| Title | Kind | line x1e-4 (median) | mid (median) | drawn frames | Outcome | Reading |
|---|---|---|---|---|---|---|
| Star Blazers 2199 E01 | anime, 3D mixed | 4.3 | 0.207 | 4/6 | anime |  |
| Knights of Sidonia S01E01 | anime, 3D-rendered | 4.1 | 0.154 | 4/6 | anime |  |
| Knights of Sidonia film | anime, 3D-rendered | 8.7 | 0.414 | 2/6 | unknown | miss, tolerated: texture too high (grain, noise or fine painted detail) |
| Tachikomatic Days 11 (3D) | anime, 3D-rendered | 17.4 | 0.046 | 4/6 | anime |  |
| Kurozuka 01 | anime, 720p | 2.9 | 0.217 | 4/6 | anime |  |
| Kino no Tabi 01 (DVD) | anime, DVD SD | 4.1 | 0.528 | 0/6 | unknown | miss, tolerated: texture too high (grain, noise or fine painted detail) |
| Boogiepop Phantom E01 | anime, WEB | 0.8 | 0.054 | 1/6 | unknown | miss, tolerated: almost no thin ink lines (soft or lineless rendering) |
| Ghost in the Shell SAC 2nd GIG E25 | anime, cel + 3D | 1.5 | 0.292 | 0/6 | unknown | miss, tolerated: almost no thin ink lines (soft or lineless rendering) |
| Turn A Gundam 01 | anime, cel-era | 14.6 | 0.229 | 4/6 | anime |  |
| Vampire Hunter D Bloodlust | anime, cel-era | 2.5 | 0.335 | 3/6 | unknown | miss, tolerated: lines and flat colour in only 3 of 6 frames (mixed scenes) |
| Arion | anime, cel-era, grain | 5.1 | 0.226 | 3/6 | unknown | miss, tolerated: lines and flat colour in only 3 of 6 frames (mixed scenes) |
| Ashita no Joe E01 | anime, cel-era, grain | 4.3 | 0.152 | 5/6 | anime |  |
| Captain Harlock TV 10 | anime, cel-era, grain | 0.1 | 0.098 | 1/6 | unknown | miss, tolerated: almost no thin ink lines (soft or lineless rendering) |
| Galaxy Express 999 film | anime, cel-era, grain | 1.1 | 0.167 | 2/6 | unknown | miss, tolerated: almost no thin ink lines (soft or lineless rendering) |
| Ideon 01 | anime, cel-era, grain | 0.1 | 0.173 | 0/6 | unknown | miss, tolerated: almost no thin ink lines (soft or lineless rendering) |
| Jin-Roh | anime, cel-era, grain | 1.2 | 0.181 | 1/6 | unknown | miss, tolerated: almost no thin ink lines (soft or lineless rendering) |
| Patlabor 1 | anime, cel-era, grain | 4.2 | 0.625 | 0/6 | unknown | miss, tolerated: texture too high (grain, noise or fine painted detail) |
| Space Adventure Cobra 01 | anime, cel-era, grain | 5.6 | 0.242 | 4/6 | anime |  |
| Vampire Hunter D 1985 | anime, cel-era, grain | 4.4 | 0.340 | 3/6 | unknown | miss, tolerated: lines and flat colour in only 3 of 6 frames (mixed scenes) |
| Venus Wars | anime, cel-era, grain | 8.3 | 0.147 | 5/6 | anime |  |
| Yamato Iscandar TV 01 | anime, cel-era, grain | 3.1 | 0.619 | 0/6 | unknown | miss, tolerated: texture too high (grain, noise or fine painted detail) |
| Bokurano 18 | anime, digital, SD | 6.6 | 0.358 | 2/6 | unknown | miss, tolerated: texture too high (grain, noise or fine painted detail) |
| Ao Ashi 01 | anime, modern digital | 2.5 | 0.240 | 3/6 | unknown | miss, tolerated: lines and flat colour in only 3 of 6 frames (mixed scenes) |
| Black Clover 001 | anime, modern digital | 0.6 | 0.233 | 0/6 | unknown | miss, tolerated: almost no thin ink lines (soft or lineless rendering) |
| Demon Slayer Infinity Castle | anime, modern digital | 10.5 | 0.290 | 3/6 | unknown | miss, tolerated: lines and flat colour in only 3 of 6 frames (mixed scenes) |
| Evangelion 3.0+1.0 (WEB) | anime, modern digital | 4.1 | 0.306 | 2/6 | unknown | miss, tolerated: lines and flat colour in only 2 of 6 frames (mixed scenes) |
| GNOSIA E11 | anime, modern digital | 8.8 | 0.163 | 5/6 | anime |  |
| Guin Saga E14 | anime, modern digital | 7.8 | 0.220 | 4/6 | anime |  |
| Mushoku Tensei S01E01 | anime, modern digital | 2.1 | 0.418 | 1/6 | unknown | miss, tolerated: texture too high (grain, noise or fine painted detail) |
| Nippon Sangoku E01 | anime, modern digital | 6.1 | 0.294 | 4/6 | anime |  |
| Solo Leveling E07 | anime, modern digital | 1.9 | 0.116 | 3/6 | unknown | miss, tolerated: almost no thin ink lines (soft or lineless rendering) |
| Summer Wars | anime, modern digital | 5.9 | 0.262 | 4/6 | anime |  |
| TO BE HERO X E13 | anime, modern digital | 3.5 | 0.419 | 2/6 | unknown | miss, tolerated: texture too high (grain, noise or fine painted detail) |
| Takt Op. Destiny E01 | anime, modern digital | 4.8 | 0.165 | 2/6 | unknown | miss, tolerated: lines and flat colour in only 2 of 6 frames (mixed scenes) |
| The Boy and the Heron | anime, modern digital | 14.1 | 0.271 | 4/6 | anime |  |
| The Summer Hikaru Died E01 | anime, modern digital | 9.8 | 0.279 | 3/6 | unknown | miss, tolerated: lines and flat colour in only 3 of 6 frames (mixed scenes) |
| Double Indemnity | live action, B&W | 0.1 | 0.586 | 0/6 | film |  |
| M 1931 | live action, B&W | 0.7 | 0.779 | 0/6 | film |  |
| Seppuku 1962 | live action, B&W | 1.6 | 0.527 | 0/6 | unknown | some line art (titles, credits or drawn art) keeps it out of film |
| The Human Condition I | live action, B&W | 2.2 | 0.643 | 0/6 | unknown | some line art (titles, credits or drawn art) keeps it out of film |
| The Third Man | live action, B&W | 0.3 | 0.803 | 0/6 | film |  |
| Throne of Blood | live action, B&W | 0.8 | 0.730 | 0/6 | film |  |
| Touch of Evil | live action, B&W | 0.1 | 0.630 | 0/6 | film |  |
| Ugetsu 1953 | live action, B&W | 0.1 | 0.591 | 0/6 | film |  |
| November 2017 | live action, B&W, dark | 0.6 | 0.476 | 0/6 | film |  |
| eXistenZ | live action, clean | 0.3 | 0.386 | 0/6 | unknown | clean or smooth picture: too little texture to call film |
| Avalon 2001 | live action, clean, stylized | 0.0 | 0.357 | 0/6 | unknown | clean or smooth picture: too little texture to call film |
| Hellboy 2004 | live action, dark | 0.3 | 0.669 | 0/6 | film |  |
| Mask of the Evil Apparition | live action, dark | 1.2 | 0.437 | 0/6 | film |  |
| Tumbbad | live action, dark | 0.9 | 0.244 | 1/6 | unknown | drawn-looking in 1 of 6 frames (credits, titles or drawn art) |
| Bob Lazar S4 | live action, documentary | 1.1 | 0.267 | 2/6 | unknown | drawn-looking in 2 of 6 frames (credits, titles or drawn art) |
| Burden of Dreams | live action, documentary | 1.2 | 0.687 | 0/6 | film |  |
| Hearts of Darkness | live action, documentary | 0.5 | 0.573 | 0/6 | film |  |
| Indie Game The Movie | live action (drawn/CG content), documentary | 0.4 | 0.326 | 0/6 | unknown | clean or smooth picture: too little texture to call film |
| Lost in La Mancha | live action, documentary | 2.6 | 0.502 | 0/6 | unknown | some line art (titles, credits or drawn art) keeps it out of film |
| Moebius | live action (drawn/CG content), documentary | 4.3 | 0.273 | 2/6 | unknown | drawn-looking in 2 of 6 frames (credits, titles or drawn art) |
| Moment of Contact | live action, documentary | 1.5 | 0.495 | 1/6 | unknown | drawn-looking in 1 of 6 frames (credits, titles or drawn art) |
| Playing Hard (3D game doc) | live action (drawn/CG content), documentary | 1.2 | 0.327 | 2/6 | unknown | drawn-looking in 2 of 6 frames (credits, titles or drawn art) |
| Room 237 | live action, documentary | 1.2 | 0.489 | 0/6 | film |  |
| Shoah | live action, documentary | 1.6 | 0.498 | 0/6 | unknown | some line art (titles, credits or drawn art) keeps it out of film |
| The AI Doc | live action, documentary | 0.2 | 0.227 | 1/6 | unknown | drawn-looking in 1 of 6 frames (credits, titles or drawn art) |
| The Act of Killing | live action, documentary | 1.1 | 0.331 | 0/6 | unknown | clean or smooth picture: too little texture to call film |
| The Commandants Shadow 2160p | live action, documentary | 1.8 | 0.444 | 0/2 | unknown | some line art (titles, credits or drawn art) keeps it out of film |
| The King of Kong | live action, documentary | 0.7 | 0.284 | 0/6 | unknown | clean or smooth picture: too little texture to call film |
| Tickled | live action, documentary | 0.9 | 0.377 | 1/6 | unknown | drawn-looking in 1 of 6 frames (credits, titles or drawn art) |
| Lee Chang-dong (first) | live action, film | 0.2 | 0.224 | 1/6 | unknown | drawn-looking in 1 of 6 frames (credits, titles or drawn art) |
| Beyond the Black Rainbow | live action, heavy grain | 0.1 | 0.637 | 0/6 | film |  |
| Dragonslayer | live action, heavy grain | 0.5 | 0.668 | 0/6 | film |  |
| Jacob's Ladder | live action, heavy grain | 0.0 | 0.361 | 0/6 | unknown | clean or smooth picture: too little texture to call film |
| Lisa and the Devil | live action, heavy grain | 0.0 | 0.337 | 0/6 | unknown | clean or smooth picture: too little texture to call film |
| Prince of Darkness | live action, heavy grain | 0.3 | 0.638 | 0/6 | film |  |
| The Black Hole 1979 | live action, heavy grain | 0.8 | 0.661 | 0/6 | film |  |
| The Fly 1986 | live action, heavy grain | 0.1 | 0.517 | 0/6 | film |  |
| The Watcher in the Woods | live action, heavy grain | 0.1 | 0.525 | 0/6 | film |  |
| Videodrome | live action, heavy grain | 0.1 | 0.767 | 0/6 | film |  |
| Resident Evil 2026 2160p | live action, modern digital | 0.0 | 0.180 | 0/3 | unknown | clean or smooth picture: too little texture to call film |
| Shaun of the Dead | live action, modern digital | 0.2 | 0.662 | 0/6 | film |  |
| Tenet 2160p | live action, modern digital | 0.5 | 0.142 | 0/2 | unknown | clean or smooth picture: too little texture to call film |
| Devil May Cry S02E01 | other animation, 3D-ish | 11.0 | 0.110 | 6/6 | anime |  |
| Big Hero 6 (Herois de Ressaca) | other animation, CG | 0.5 | 0.449 | 0/6 | film |  |
| The Black Cauldron | other animation, drawn, not anime | 2.4 | 0.512 | 1/6 | unknown |  |
| Scavengers Reign E01 | other animation, western | 33.6 | 0.406 | 0/6 | unknown |  |
| X-Men 97 E01 | other animation, western | 8.2 | 0.174 | 1/2 | unknown |  |

## Counts

| Kind | Files | anime | film | unknown |
|---|---|---|---|---|
| anime | 36 | 13 | 0 | 23 |
| live action | 39 | 0 | 20 | 19 |
| live action (drawn/CG content) | 3 | 0 | 0 | 3 |
| other animation | 5 | 1 | 1 | 3 |

## Reading of the cases that are not plain anime or live action

- Devil May Cry S02 (western 3D-ish animation) comes out anime (6 of 6 frames): flat shaded colour
  with inked outlines is drawn animation in every way the measure can see. Wanted, not an error.
- Big Hero 6 (3D animation, lit like film, textured) comes out film. It is not live action, but
  no outcome other than unknown is wrong for it yet: there is no film network file.
- The Black Cauldron (1985 painted cels, grain), Scavengers Reign, X-Men 97: unknown.
- Moebius, Playing Hard and Indie Game (live action with drawn art or game footage): unknown,
  none of them reached 4 of 6 drawn-looking frames (Moebius and Playing Hard have 2 of 6).

## The folder completes the picture

The picture alone leaves 23 of 36 anime unknown, among them the three files this work started
from (Bokurano 18, Ao Ashi 01, Black Clover). So the player adds what the library already says:
a file under a folder named `anime` or `animes` (any case, any depth) whose scan answered
unknown is anime (`neural::with_shelf`). A film verdict is never overridden, and nothing is
decided before the scan answers. On this set: 36 of 36 anime are anime (all sit under
`Animes`), live action is unchanged (none sits there). The hint is applied when the answer
arrives, not stored in the cache, so moving a file changes it.

## Misses of anime by the picture alone (23 of 36 are unknown, none is film)

Three causes, in the table's last column: no thin ink lines (soft or lineless rendering: Black
Clover, Ideon, Captain Harlock, Galaxy Express, Jin-Roh, Boogiepop, Ghost in the Shell, Solo
Leveling: 8 files); texture too high (DVD, noisy or heavy-grain sources: Kino no Tabi, Patlabor,
Yamato, Bokurano, Mushoku Tensei, TO BE HERO X, Knights of Sidonia film: 7 files); lines and flat
colour present, but in only 2 or 3 of the 6 frames (mixed scenes: Ao Ashi, Arion, Demon Slayer,
Hikaru, both Vampire Hunter D, Takt, Evangelion: 8 files). Each is tolerated by the requirement
and costs only "no network by `auto`"; the keys `anime` and `film` still force.

## Cautions

- The thresholds were tuned on these same 83 files: the margin is in-sample, there is no
  held-out set.
- A 2160p file gives only 2 keyframes (3 in scope ratio): the scan stops at 32 M pixels. That
  is why Tenet and Resident Evil 2026 have 2 and 3 frames. The anime verdict needs 3 measurable
  frames (`ANIME_MIN_FRAMES`), so a 16:9 2160p file is never anime by the picture; film still
  needs 2. HDR gets no network in `decide` anyway.
- The verdict is a majority over 6 keyframes: a short file or one with long credits has fewer
  useful frames.
- Not measured: The Mark of Cain (MPEG-4 part 2 in AVI, the scan has no decoder) and Kite
  (MPEG-2); both stay unknown because the scan fails for them, as before.

## Cost

The measure runs on the keyframes the scan already holds in memory. Measured on the real scan
(one thread, nice 19, 3-core quota): 34 to 127 ms per 1080p file for 6 keyframes, about 100 ms
typical (Bokurano 720p 45 ms, Kino 576p 34 ms, Tenet 2160p 42 ms for 2 frames, Resident Evil
2160p 149 ms for 3 frames). The whole scan of a file takes 1 to 5 s in the same runs, so the
measure is about 3 to 8 percent of it. It does not touch playback: it runs on the scan worker.

## Reproduce

`target/release/examples/content-measure FILE...` prints one JSON line per file (verdict,
`[line, mid]` per keyframe, scan seconds); run it through `scripts/cpu-proof-guard.py --heavy --`.
A change of the rule or the thresholds must change the cache version byte (`MAGIC` in
`grain_scan.rs`): the cache stores the outcome, not the measures.
