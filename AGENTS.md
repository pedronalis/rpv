# RPV execution rules

- No push or PR without Pedro saying “publica agora”.
- Run every CPU build, test, fuzz campaign and CPU oracle through `python3 scripts/cpu-proof-guard.py --heavy -- <command>`. It applies quiet-run, nice 19 with an inherited ceiling against self-priority boosts, four CPUs, memory limits and timing arbitration to the whole owned job.
- Exit 75 means the job yielded to timing or Pedro’s installed player. Preserve partial evidence; retry after the guard permits work. Interrupted fuzz time does not count toward a 600-second proof.
- Keep Cargo targets exclusive to each checkout. The CPU guard scopes its default by real checkout path; explicit targets and artifact collectors must use the same exclusive directory. Never promote generated shaders from a shared worktree cache.
- Invoke the CPU guard from the build checkout. A script that changes checkout must set its own exclusive Cargo target; the caller's default cannot infer an internal `cd`.
- GPU/offscreen proofs retain their dedicated GPU guardian; do not nest GPU scopes inside the CPU runner. They yield to display timing through the shared GPU lock and display guards.
- Timing proofs use `phase3-screen-guard.py` (including frozen startup copies), which drains owned CPU work before starting the player. Never bypass the guard or alter a frozen player to refresh helper pins.
- Do not run heavy CPU or GPU work while Pedro is watching in his desktop player. Never stop his player or another project’s process.
- Never use gamescope headless. Use the existing isolated-Hyprland guards and stop on any Xid latch.
- Keep 5% of the weekly quota reserved for failed 3.8/A.3/7.8 proofs.
