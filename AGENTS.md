# RPV execution rules

- No push or PR without Pedro saying “publica agora”.
- Implement image restoration in the project's Rust engine with in-house GPU shaders and model weights. Do not incorporate third-party restoration code, shaders, models, or new dependencies.
- Run every CPU build, test, fuzz campaign and CPU oracle through `python3 scripts/cpu-proof-guard.py --heavy -- <command>`. It applies quiet-run, nice 19 with an inherited ceiling against self-priority boosts, four CPUs, memory limits and timing arbitration to the whole owned job.
- Exit 75 means the job yielded to timing or Pedro’s installed player. Preserve partial evidence; retry after the guard permits work. Interrupted fuzz time does not count toward a 600-second proof.
- Keep Cargo targets exclusive to each checkout. The CPU guard scopes its default by real checkout path; explicit targets and artifact collectors must use the same exclusive directory. Never promote generated shaders from a shared worktree cache.
- Invoke the CPU guard from the build checkout. A script that changes checkout must set its own exclusive Cargo target; the caller's default cannot infer an internal `cd`.
- GPU/offscreen proofs retain their dedicated GPU guardian; do not nest GPU scopes inside the CPU runner. They yield to display timing through the shared GPU lock and display guards.
- Timing proofs use `phase3-screen-guard.py` (including frozen startup copies), which drains owned CPU work before starting the player. Never bypass the guard or alter a frozen player to refresh helper pins.
- Do not run heavy CPU or GPU work while Pedro is watching in his desktop player. Never stop his player or another project’s process.
- Never use gamescope headless. Use the existing isolated-Hyprland guards and stop on any Xid latch.
- Keep 5% of the weekly quota reserved for failed 3.8/A.3/7.8 proofs.
- Call `phase3-screen-guard.py` with the command directly, no `--` separator. From a secondary worktree call the main checkout's copy (`/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py`); a worktree's own copy always yields (exit 75).
- The screen guard also yields (exit 75) while the displays are asleep. Wait for it; never wake the display or bypass.
- The guards treat `~/.local/bin/rpv` as Pedro's own player. Run proofs of the installed build on a byte copy elsewhere, never on that path.
- A fresh worktree needs a symlink to the main checkout's `test-data`; missing data fails tests without any code defect. The ignored tests in `crates/rpv-vkvideo/tests/motion_gpu.rs` also need `target/judder-analysis` and `target/motion-f3`, deleted on 18/11: regenerate them before running those tests.
- Run whole-player timing proofs in the isolated Hyprland (skill `hyprland-isolado`). Start only when the previous isolated instance is down and GPU utilisation is under 25%. A run disturbed by Pedro's use of the machine is invalid, not a failure: rename it, keep it, rerun.
- Install from the branch and commit the installed build came from, never an older base. Keep a rollback copy in `target/installed-before-<name>/`, replace the binary by copy-then-rename, and record origin, SHA-256 and rollback path in `handoff.md`.
- After every install, run `scripts/warm-shader-cache.sh` (about 1 min, off screen): the first open after an update compiled shaders for 5-7 s on a cold driver cache, 0.6-1.0 s after it (01/12). Exit 75 means his player or an isolated Hyprland is up: rerun when free, never force it.
- A paused player shows the original picture, so a paused screenshot proves nothing about interpolation. Capture interpolated pictures from an engine dump.
- The GPU is 2-3 times slower for 0.3-0.45 s after an idle stretch (low power state). A cost gate measured on a warm card does not cover that case.
- Releases, versions and the updater never make someone on an older rpv reinstall or downgrade by hand: every published version must still update itself to the newest one, through a bridge release when a change breaks the path (14/12: "pq precisa reinstalação manual?"; 15/12: "fazer elas rebaixarem o aplicativo é um tiro no pé").
- The player must open every kind of video and has no FFmpeg fallback: a demuxer or decoder bug fixed in one format is checked across its whole class (the other containers, codecs and sample formats on the same path) before it is called fixed (16/12: "o player precisa funcionar com todo o tipo de vídeo").

## Regras do observa

- Graphical tests that need a free screen (timing, captures, VRR pacing) run in `hypr-isolado` (skill `hyprland-isolado`) with the PC in normal use; never wait for Pedro's screen to sleep or ask him to step away (13/11: "faça isso no hypr isolado").
- Image work aims at visibility: artifact removal and an upscale-like redraw, never sharpening, and the source grain stays (17/11: "não é nitidez que eu quero... quero algo como se fosse um upscale"; "removeu totalmente o grão"). Never drop an improvement for being small (15/11: "Eu quero qualquer ganho, mesmo que seja pouco").
- Restoration and upscaling are ours, in Rust: no third-party models or shaders in the pipeline; AnimeJaNai is a benchmark, not a part (21/11: "não quero nada de terceiros, tudo feito por nós com rust").
- Every UI text (settings, the I panel, notices) follows the language selected in the player; no hardcoded pt-BR string (26/11: "deve ser responsivo ao idioma selecionado").
- A test variant that won is merged into the official `rpv` right away, and its test builds and launchers are removed without asking (24/11: "pq vc já não mergeou com a nova interface e deixa só o rpv oficial").
