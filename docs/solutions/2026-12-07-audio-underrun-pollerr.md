# Picture froze 1-2 s on pans: cpal 0.17 never recovered from POLLERR

Symptom: in Camera/Completa, entering and leaving a pan froze the picture for 1-2 s; the log showed
`erro de áudio: ... POLLERR` then `saída de áudio parada; reabrindo`.

Cause: the audio clock drives the picture. A load spike made the output underrun; with another
program keeping the PipeWire sink running, PipeWire's ALSA plugin answers with POLLERR, and cpal
0.17 returned that error without `prepare()`, so the stream stayed dead until the watchdog
(`STALLED` = 1 s) reopened it. Each reopened stream often died again the same way.

Fix: cpal 0.18 (`realtime` feature keeps the thread priority boost) lets POLLERR fall through to
`avail()`, gets EPIPE and prepares the stream: 82 ms stand-still, no reopen.

Reproduce: `output_recovers_quickly_from_an_underrun` (ignored; needs a sound server). It only hits
POLLERR while another stream plays: run it with `pw-cat -p --raw --format s16 --rate 48000
--channels 2 - < /dev/zero` in the background. With the sink suspended it is a plain underrun that
cpal 0.17 also survived, so a silent machine hides the bug.

Rejected: a faster watchdog (reopen 100 ms after an error) got to ~0.2 s but looped on new streams
that report one POLLERR while linking, and reopened streams kept dying.
