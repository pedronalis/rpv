"""Confirm asynchronous isolated output configuration before starting timing."""
import json
from pathlib import Path
import time


def settled_queries(run, folder, *, clock=time.monotonic, sleep=time.sleep, timeout=5):
    requested = None

    def call(*command):
        nonlocal requested
        query = command == ('hypr-isolado', 'ctl', '-j', 'monitors')
        if not query or requested is None:
            result = run(*command)
            if command[:2] == ('hypr-isolado', 'monitor'):
                requested = command[2]
            return result
        started = clock()
        observations = []
        while True:
            result = run(*command)
            monitors = json.loads(result.stdout)
            observations.append(dict(elapsed=clock()-started, monitors=monitors))
            ready = [m for m in monitors if m.get('name') == requested
                     and m.get('width') == 2560 and m.get('height') == 1440
                     and isinstance(m.get('refreshRate'), (int, float))
                     and 160 <= m['refreshRate'] <= 170]
            Path(folder, 'mode-settle.json').write_text(json.dumps(observations, indent=2))
            if len(monitors) == len(ready) == 1:
                return result
            if clock()-started >= timeout:
                raise RuntimeError('isolated output did not reach 2560x1440 at 165 Hz; see mode-settle.json')
            sleep(.05)
    return call


def configure(folder, run, frozen_helper, rate=165):
    namespace = dict(json=json, run=settled_queries(run, folder), TARGET=Path(folder), PREFIX='display')
    exec(Path(frozen_helper).read_text(), namespace)
    namespace['set_highrate_mode'](rate)
