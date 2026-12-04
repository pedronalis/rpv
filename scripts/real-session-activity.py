#!/usr/bin/env python3
"""Observe only the real compositor's IPC; never dispatch or signal its clients.

Any new top-level window invalidates an isolated proof, including one opened
by an existing process. This is an environment rule, independent of app names
and checker results. Window titles are deliberately neither stored nor logged.
"""
import csv
import datetime
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import time
import uuid

spec = importlib.util.spec_from_file_location('real_display', Path(__file__).with_name('real-display.py'))
real_display = importlib.util.module_from_spec(spec)
spec.loader.exec_module(real_display)

ROOT = Path(__file__).resolve().parents[1]
RULE = 'new-real-session-graphical-client-v1'


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def save(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix('.tmp')
    temporary.write_text(json.dumps(value, indent=2) + '\n')
    temporary.replace(path)


def real_environment():
    environment = dict(os.environ, **real_display.display_environment(ROOT))
    signature = environment['HYPRLAND_INSTANCE_SIGNATURE']
    assert signature and '/' not in signature, 'invalid real compositor identity'
    return environment


def process_identity(pid):
    """A PID alone cannot identify a client after PID reuse."""
    try:
        path = Path('/proc')/str(pid)
        fields = (path/'stat').read_text().rsplit(') ', 1)[1].split()
        return dict(pid=int(pid), start_ticks=int(fields[19]),
                    boot_id=Path('/proc/sys/kernel/random/boot_id').read_text().strip())
    except (OSError, ValueError, IndexError):
        return None


def real_clients(environment):
    observed = subprocess.run(['hyprctl', '-j', 'clients'], env=environment,
                              capture_output=True, text=True, check=True, timeout=2)
    clients = json.loads(observed.stdout)
    assert isinstance(clients, list), 'invalid client snapshot'
    rows = []
    for client in clients:
        if client.get('mapped') is not True:
            continue
        identity = process_identity(client['pid'])
        rows.append(dict(address=client['address'], window_class=client.get('class', ''),
                         xwayland=client.get('xwayland'), identity=identity))
    return rows


class Unavailable(RuntimeError):
    pass


class NewClient(RuntimeError):
    pass


class Watch:
    def __init__(self, environment=None, *, connection=None, clients=None, output=None):
        self.environment = real_environment() if environment is None else environment
        self.session = self.environment['HYPRLAND_INSTANCE_SIGNATURE']
        self.events = []
        self.pending = b''
        self.output = output or ROOT/'target/phase3-8/desktop-activity'/ (uuid.uuid4().hex+'.json')
        self.connection = connection
        try:
            if self.connection is None:
                self.connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.connection.settimeout(2)
                address = Path(self.environment['XDG_RUNTIME_DIR'])/'hypr'/self.session/'.socket2.sock'
                self.connection.connect(str(address))
            self.connection.setblocking(False)
            self.baseline = real_clients(self.environment) if clients is None else clients
            # Subscribe before the snapshot. All queued events precede this proof.
            self._drain(armed=False)
            self.started = datetime.datetime.now().astimezone().isoformat()
            self.publish('ARMED')
        except BaseException:
            self.close()
            raise

    def publish(self, state, error=None):
        self.receipt = dict(rule=RULE, session=self.session, state=state,
                            started=self.started, baseline=self.baseline,
                            events=self.events, error=error)
        save(self.output, self.receipt)

    def _drain(self, *, armed=True):
        consumed = 0
        while True:
            try:
                chunk = self.connection.recv(65536)
            except BlockingIOError:
                break
            if not chunk:
                raise Unavailable('real compositor event socket disconnected')
            consumed += len(chunk)
            self.pending += chunk
            if consumed > 1024*1024 or len(self.pending) > 1024*1024:
                raise Unavailable('real compositor event stream exceeded bounded buffer')
            while b'\n' in self.pending:
                line, self.pending = self.pending.split(b'\n', 1)
                if not line.startswith(b'openwindow>>') or not armed:
                    continue
                fields = line[len(b'openwindow>>'):].decode('utf-8', errors='replace').split(',', 3)
                if len(fields) != 4 or not fields[0]:
                    raise Unavailable('malformed real compositor openwindow event')
                self.events.append(dict(kind='openwindow', session=self.session,
                                        # IPC has no server timestamp. This is
                                        # observation time, not inferred open time.
                                        time=datetime.datetime.now().astimezone().isoformat(),
                                        mono_ns=time.monotonic_ns(), address=fields[0],
                                        window_class=fields[2], origin='real-compositor-ipc'))

    def check(self):
        self._drain()
        if self.events:
            self.publish('INTERRUPTED')
            raise NewClient('new graphical client in the real session')

    def close(self):
        if self.connection is not None:
            self.connection.close()

    def finish(self, command, *, guard_error=None):
        error = None
        try:
            self._drain()
        except (OSError, Unavailable) as observed_error:
            error = str(observed_error)
        self.publish('UNAVAILABLE' if error else ('INTERRUPTED' if self.events else 'CLOSED'), error)
        self.receipt['guard_error']=guard_error
        save(self.output,self.receipt)
        if '--result' in command:
            result = Path(command[command.index('--result')+1])
            if result.exists():
                outcome = json.loads(result.read_text())
                if outcome.get('folder') and self.events:
                    review(Path(outcome['folder'])/'outcome.json', self.receipt,
                           Path(outcome['folder'])/'desktop-activity.json')
        return bool(self.events or error)


def presentation_window(outcome):
    """Use recorded monotonic/wall anchors, never source PTS as wall time."""
    folder = Path(outcome['folder'])
    with (folder/'resources.jsonl').open() as stream:
        anchor = json.loads(next(stream))
    with (folder/'timing.csv').open() as stream:
        rows = csv.DictReader(stream)
        last = None
        for row in rows:
            if row.get('actual_ns') and int(row['actual_ns']) > 0:
                last = row
    if last is None:
        raise ValueError('no presentation report')
    delta = int(last['actual_ns'])/1e9-anchor['mono']
    end = datetime.datetime.fromisoformat(anchor['time']) + datetime.timedelta(seconds=delta)
    return datetime.datetime.fromisoformat(outcome['started']), end


def matching_events(receipt, start, end):
    if receipt.get('rule') != RULE or not receipt.get('session') or receipt.get('guard_error'):
        return []
    found = []
    for event in receipt.get('events', []):
        if event.get('kind') not in ('openwindow', 'client_start'):
            continue
        if event.get('session') != receipt['session']:
            continue
        if event.get('origin') not in ('real-compositor-ipc', 'real-client-identity-and-journal'):
            continue
        if event['kind'] == 'client_start':
            if not historical_identity_matches(event, receipt['session']):
                continue
        when = datetime.datetime.fromisoformat(event['time'])
        if start <= when <= end:
            found.append(event)
    return found


def historical_identity_matches(event, session):
    try:
        identity = event['identity']
        if not (identity['pid'] > 0 and identity['start_ticks'] > 0 and identity['boot_id']):
            return False
        evidence = {}
        for key in ('journal_evidence', 'snapshot_evidence'):
            item = event[key]
            if sha(item['path']) != item['sha256']:
                return False
            evidence[key] = json.loads(Path(item['path']).read_text())
        snapshot = evidence['snapshot_evidence']
        if snapshot['session'] != session or not any(
                c['identity'] == identity and c['address'] == event['address'] for c in snapshot['clients']):
            return False
        when = datetime.datetime.fromisoformat(event['time']).timestamp()
        kernel_start = event['boot_time_epoch'] + identity['start_ticks']/event['clock_ticks_per_second']
        if not 0 <= when-kernel_start <= 10:
            return False
        return any(isinstance(row.get('MESSAGE'), str) and row['MESSAGE'].startswith('Started ')
                   and re.search(r'(?<!\d)'+str(identity['pid'])+r'(?!\d)', row['MESSAGE'])
                   and abs(int(row['__REALTIME_TIMESTAMP'])/1e6-when) < .001
                   for row in evidence['journal_evidence'])
    except (OSError, ValueError, KeyError, TypeError, ZeroDivisionError):
        return False


def review(outcome_path, receipt, output):
    """Write a derived environment verdict; raw checker/outcome files stay intact."""
    outcome_path = Path(outcome_path).resolve()
    outcome = json.loads(outcome_path.read_text())
    try:
        start, end = presentation_window(outcome)
        events = matching_events(receipt, start, end)
    except (OSError, ValueError, KeyError, StopIteration, TypeError):
        events = []
    derived = dict(rule=RULE, state='INTERRUPTED' if events and eligible_outcome(outcome) else 'UNCHANGED',
                   raw_outcome=str(outcome_path), raw_outcome_sha256=sha(outcome_path),
                   raw_state=outcome.get('state'), raw_checker_exit=outcome.get('checker_exit'),
                   observation=receipt, events=events,
                   inputs={str(Path(outcome['folder'])/name):sha(Path(outcome['folder'])/name)
                           for name in ('timing.csv', 'resources.jsonl')
                           if (Path(outcome['folder'])/name).exists()})
    save(output, derived)
    return derived


def eligible_outcome(outcome):
    return (outcome.get('state') in ('PASSED', 'FAILED', 'INTERRUPTED')
            and not any(outcome.get(key) for key in ('error', 'cleanup_error', 'final_kernel_error', 'postcheck_error'))
            and (outcome.get('state') != 'FAILED' or bool(outcome.get('checker_exit'))))


def interrupted(outcome):
    """Only a bound, in-window observation may supersede a raw timing failure."""
    try:
        # Environment overlap cannot excuse a safety, cleanup or kernel failure.
        if not eligible_outcome(outcome):
            return False
        folder = Path(outcome['folder']).resolve()
        raw = folder/'outcome.json'
        receipt = json.loads((folder/'desktop-activity.json').read_text())
        if (receipt.get('state') != 'INTERRUPTED' or receipt.get('rule') != RULE
                or receipt.get('raw_outcome') != str(raw)
                or receipt.get('raw_outcome_sha256') != sha(raw)
                or json.loads(raw.read_text()) != outcome):
            return False
        expected = {str(folder/name) for name in ('timing.csv', 'resources.jsonl')}
        if set(receipt['inputs']) != expected or any(sha(p) != h for p,h in receipt['inputs'].items()):
            return False
        start, end = presentation_window(outcome)
        return bool(matching_events(receipt['observation'], start, end))
    except (OSError, ValueError, KeyError, StopIteration, TypeError):
        return False


def retry_interruption(code, outcome):
    outcome = outcome or {}
    if interrupted(outcome):
        return True
    return (outcome.get('state') not in ('FAILED', 'ERROR')
            and outcome.get('checker_exit', 0) == 0
            and (code == 75 or outcome.get('state') == 'INTERRUPTED'))


if __name__ == '__main__':
    import argparse
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--review',type=Path,required=True)
    parser.add_argument('--observation',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    result=review(args.review,json.loads(args.observation.read_text()),args.output)
    print(json.dumps({k:result[k] for k in ('rule','state','raw_state','raw_checker_exit')}))
    raise SystemExit(0 if result['state']=='INTERRUPTED' else 1)
