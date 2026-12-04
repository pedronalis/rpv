#!/usr/bin/env python3
"""Identify the real Hyprland session the guards observe; never dispatch to it."""
import json
import os
from pathlib import Path


class SessionUnknown(OSError):
    """No single live real session: callers must stay closed."""


def session_display(folder, proc_root):
    """The Wayland display of a live compositor, from its `hyprland.lock`; None when it is gone."""
    try:
        pid, display = (folder/'hyprland.lock').read_text().split()
        executable = Path(os.readlink(proc_root/str(int(pid))/'exe').removesuffix(' (deleted)'))
        return display if executable.name == 'Hyprland' and (folder/'.socket.sock').exists() else None
    except (OSError, ValueError):
        return None


def display_environment(root, proc_root=Path('/proc')):
    """The pinned session, or the only live one when a restart replaced it.

    Isolated sessions keep their sockets in a runtime directory of their own,
    so only real sessions appear under the pinned one.
    """
    manifest = Path(root)/'target/phase2-dpms-supervisor/manifest.json'
    if manifest.exists():
        config = json.loads(manifest.read_text())
        pinned = config['display_environment']
        if not (pinned.get('HYPRLAND_INSTANCE_SIGNATURE') and pinned.get('XDG_RUNTIME_DIR')):
            return pinned
        sessions = Path(pinned['XDG_RUNTIME_DIR'])/'hypr'
        if session_display(sessions/pinned['HYPRLAND_INSTANCE_SIGNATURE'], proc_root):
            return pinned
        live = [(folder.name, display) for folder in sessions.glob('*')
                if (display := session_display(folder, proc_root))]
        if len(live) != 1:
            raise SessionUnknown(f'{len(live)} live real sessions')
        return dict(pinned, HYPRLAND_INSTANCE_SIGNATURE=live[0][0], WAYLAND_DISPLAY=live[0][1])
    runtime_dir = os.environ.get('XDG_RUNTIME_DIR') or f'/run/user/{os.getuid()}'
    sessions = Path(runtime_dir)/'hypr'
    live = [(folder.name, display) for folder in sessions.glob('*')
            if (display := session_display(folder, proc_root))]
    if len(live) != 1:
        raise SessionUnknown(f'{len(live)} live real sessions')
    return {
        'XDG_RUNTIME_DIR': runtime_dir,
        'HYPRLAND_INSTANCE_SIGNATURE': live[0][0],
        'WAYLAND_DISPLAY': live[0][1],
    }
