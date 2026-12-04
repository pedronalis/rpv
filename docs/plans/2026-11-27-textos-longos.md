# Long texts and many tracks

Goal: the tracks panel, the episode corner, the switch notice and the subtitle-looks page stay
readable with long names and many tracks or looks, as drawn in the approved artifact
(claude.ai/artifact/XvUUyNAMNX42PnbvFMMR6P, v4). Branch `feat/textos-longos` from `a83c71e`.

## Contracts

- `track_items(streams, kind, active, prefs: &[String], sidecar: Option<bool>, lang) -> Vec<TrackItem>`
  (`sidecar`: `Some(shown)` when a `.srt` sits beside the file). `TrackItem { id, name, detail, active }`
  keeps its shape; `id: None` stays "Sem legenda"; the sidecar entry carries `Action::Sidecar`.
  - name = language (+ " (region)" only when the file has the same language in two regions, or for
    Chinese scripts); detail = qualifiers ("Forçada", "SDH", "Só falas", "Da dublagem",
    "Placas e músicas", "Comentário") then the title's leftover, joined " · "; a leftover that is
    only codec/channel words is hidden; tracks still identical get the codec (+ layout for audio).
  - order: preferred languages first in preference order (own kind's list, then the other kind's),
    the rest by folded name; sidecar first; "Sem legenda" last.
- Sidecar: a flag beside `subtitle_index` (`sidecar_shown`), never a reserved index. Embedded pick
  turns it off; `Action::Sidecar` and `j` turn it on. Reopen/resume shows the sidecar again
  (today's behaviour). Own commit, /code-review.
- Panel mode: two-line entries while the natural height fits `SHEET_ROOM`; else the whole panel is
  one-line (52 px name, 30 px detail 18 px after it, 76 px pitch), each column a `Rows` window from
  under the header to design y 1010, count "· N" (tracks, not "Sem legenda") on a column that scrolls.
- Episode: number in the last " - " part; dotted names with a year and tokens after it read
  "Name (YYYY)". Wide title wraps to two lines; `p.header` grows.
- Looks page: list in its own `Rows`; fields fixed; Posição and Aplicar under Fundo; one action row
  under the list; names cut with "…"; rename shows the tail; opening scrolls to the active look.

## Steps

- [x] 1. Episode parse + two-line title. Proof: `cargo test -p rpv episode` via the CPU guard (~2 min).
- [x] 2. Track names, order, notice detail, panel modes. Proof: `cargo test -p rpv ui::` (~3 min) + captures p1/p2/p3/p5 in hypr-isolado.
- [x] 3. Sidecar entry (engine flag). 🔍 Proof: playback tests + p2 capture.
- [x] 4. Looks page. Proof: `cargo test -p rpv looks` + captures p6–p10.
- [x] 5. Install with rollback `target/installed-before-textos-longos/`, handoff entry.

## Risks

- Other fronts install into `~/.local/bin/rpv`: check its SHA-256 against handoff before installing.
