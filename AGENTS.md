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
- Call `phase3-screen-guard.py` with the command directly, no `--` separator. From a secondary worktree call the main checkout's copy (`/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py`); a worktree's own copy always yields (exit 75).
- The screen guard also yields (exit 75) while the displays are asleep. Wait for it; never wake the display or bypass.
- The guards treat `~/.local/bin/rpv` as Pedro's own player. Run proofs of the installed build on a byte copy elsewhere, never on that path.
- A fresh worktree needs symlinks to the main checkout's `test-data` and to `target/judder-analysis` and `target/motion-f3*` (today only under `~/dev/worktrees/rpv-ritmo/target/`) before `crates/rpv-vkvideo/tests/motion_gpu.rs` can pass; missing data fails tests without any code defect.
- Run whole-player timing proofs in the isolated Hyprland (method: `target/f5-isolado/README.txt`). Start only when the previous isolated instance is down and GPU utilisation is under 25%. A run disturbed by Pedro's use of the machine is invalid, not a failure: rename it, keep it, rerun.
- Install from the branch and commit the installed build came from, never an older base. Keep a rollback copy in `target/installed-before-<name>/`, replace the binary by copy-then-rename, and record origin, SHA-256 and rollback path in `handoff.md`.
- A paused player shows the original picture, so a paused screenshot proves nothing about interpolation. Capture interpolated pictures from an engine dump.
- The GPU is 2-3 times slower for 0.3-0.45 s after an idle stretch (low power state). A cost gate measured on a warm card does not cover that case.
