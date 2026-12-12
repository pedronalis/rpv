# Lab: process pool forked after OpenCV hangs

**Symptom (11/12):** `python -m unittest discover` in `lab/nn` hung forever; every test file passed alone.

**Cause:** `retarget.generate` used `ProcessPoolExecutor` with the Linux default `fork`. An earlier test had already
called OpenCV, whose thread pool holds an internal lock; the forked child inherited it locked and blocked in
`cv2.setNumThreads(1)` (seen with `python -X faulthandler` and `timeout -s ABRT`).

**Fix:** `mp_context=multiprocessing.get_context("spawn")` (lab `5ee39af`). Any lab pool created in a process that may
already have touched cv2 or torch threads must use spawn or forkserver.

**Finding a hang:** run the suite under `-X faulthandler` with `timeout -s ABRT <s>`; the dump names the stuck frame.
