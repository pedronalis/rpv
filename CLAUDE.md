@AGENTS.md

# Claude Code only

- Reports to Pedro: plain pt-BR, effects only, no file, commit or symbol names. Code, commits and comments stay in English.
- Read the top section of `handoff.md` first; it is the running state. Navigation map: `docs/codemap.md`.
- Multi-session work lives in `docs/plans/<date>-<slug>.md`, steps marked `[x]` when proven. Lessons go in `docs/solutions/`.
- No cost ceiling on subagent rounds in this project (Pedro, 19/11: "Sem teto nesse projeto"). Still sum the usage in the rounds' transcripts and report the running total; a round of 60-90 tool calls costs about US$ 4-5, not US$ 1-2.
- Multi-step optimisation plans run fast: executors are Opus medium (not high), small steps go together in one round, each step proves itself with the cheapest ruler that separates gain from noise, and code review happens once at the end over the whole branch, not per step (15/12: "as etapas estão demorando muito, use opus medium e só revise lá no final").
- Timing, GPU and install rules are in `AGENTS.md`; follow them exactly.
- A test variant that won is merged into the official `rpv` right away, and its test builds and launchers are removed without asking (24/11: "pq vc já não mergeou com a nova interface e deixa só o rpv oficial").
- Graphical tests that need a free screen (timing, captures, VRR pacing) run in `hypr-isolado` (skill `hyprland-isolado`) with the PC in normal use; never wait for Pedro's screen to sleep or ask him to step away (13/11: "faça isso no hypr isolado").
- Image work aims at visibility: artifact removal and an upscale-like redraw, never sharpening, and the source grain stays (17/11: "não é nitidez que eu quero... quero algo como se fosse um upscale"; "removeu totalmente o grão"). Never drop an improvement for being small (15/11: "Eu quero qualquer ganho, mesmo que seja pouco").
- Restoration and upscaling are ours, in Rust: no third-party models or shaders in the pipeline; AnimeJaNai is a benchmark, not a part (21/11: "não quero nada de terceiros, tudo feito por nós com rust").
- Every UI text (settings, the I panel, notices) follows the language selected in the player; no hardcoded pt-BR string (26/11: "deve ser responsivo ao idioma selecionado").

Critical, again: no push without "publica agora"; heavy CPU only through the guards.
