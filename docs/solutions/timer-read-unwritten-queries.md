# A timestamp read must cover only the points the draw wrote

Symptom: from 12/12 (commit 52ca8b37) to 14/12 the picture, final and in-between costs were never
sampled without `RPV_GPU_PROFILE`. The interpolation stride ran on estimates only, so a weak card
never thinned the in-between pictures, and the first-video fit had no load to read.

Cause: the batched read asked for points 0..=5 in one `get_query_pool_results`, but a draw without
the stage file writes only points 0 and 3..=5. Without `WAIT`, an unwritten query answers
`NOT_READY`; ash turns that into `Err`, and the read gave up every time without a word.

Rule: a timer read covers only the queries `mark` writes in that mode. Points that only the stage
file writes are read only when the stage file is on. A silent `Err` on a profiling read needs a test
or a log, or it hides for good.

Proof: a real playback, not a unit test: the first-video fit logs `rpv: fit: busy 0.xx` with a
number. `busy ?` means the read failed again.
