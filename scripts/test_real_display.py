import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec=importlib.util.spec_from_file_location('real_display',Path(__file__).with_name('real-display.py'))
display=importlib.util.module_from_spec(spec);spec.loader.exec_module(display)


class RealDisplayTests(unittest.TestCase):
    def setUp(self):
        temporary=tempfile.TemporaryDirectory();self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name);self.proc=self.root/'proc'
        manifest=self.root/'target/phase2-dpms-supervisor/manifest.json';manifest.parent.mkdir(parents=True)
        self.pinned={'HYPRLAND_INSTANCE_SIGNATURE':'old','XDG_RUNTIME_DIR':str(self.root/'run'),'WAYLAND_DISPLAY':'wayland-1'}
        manifest.write_text(json.dumps({'display_environment':self.pinned}))

    def session(self,name,pid,program='Hyprland',wayland='wayland-1'):
        folder=self.root/'run/hypr'/name;folder.mkdir(parents=True)
        (folder/'hyprland.lock').write_text(f'{pid}\n{wayland}\n');(folder/'.socket.sock').touch()
        if program:
            entry=self.proc/str(pid);entry.mkdir(parents=True);(entry/'exe').symlink_to('/usr/bin/'+program)

    def found(self):
        return display.display_environment(self.root,self.proc)

    def test_live_pinned_session_wins_over_another(self):
        self.session('old',1);self.session('new',2)
        self.assertEqual(self.found(),self.pinned)

    def test_restart_moves_to_the_only_live_session(self):
        self.session('new',2,wayland='wayland-2')
        self.assertEqual(self.found(),dict(self.pinned,HYPRLAND_INSTANCE_SIGNATURE='new',WAYLAND_DISPLAY='wayland-2'))

    def test_leftover_of_a_crashed_session_is_not_live(self):
        self.session('old',1,program=None);self.session('reused',3,program='bash');self.session('new',2)
        self.assertEqual(self.found()['HYPRLAND_INSTANCE_SIGNATURE'],'new')

    def test_none_or_two_live_sessions_stay_closed(self):
        with self.assertRaises(display.SessionUnknown):self.found()
        self.session('a',2);self.session('b',3)
        with self.assertRaises(display.SessionUnknown):self.found()

    def test_discovers_single_live_session_without_manifest(self):
        import os
        from unittest.mock import patch
        (self.root/'target/phase2-dpms-supervisor/manifest.json').unlink()
        with patch.dict(os.environ, {'XDG_RUNTIME_DIR': str(self.root/'run')}):
            with self.assertRaises(display.SessionUnknown):
                self.found()
            self.session('only', 5, wayland='wayland-7')
            self.assertEqual(
                self.found(),
                {
                    'XDG_RUNTIME_DIR': str(self.root/'run'),
                    'HYPRLAND_INSTANCE_SIGNATURE': 'only',
                    'WAYLAND_DISPLAY': 'wayland-7',
                },
            )
            self.session('other', 6, wayland='wayland-8')
            with self.assertRaises(display.SessionUnknown):
                self.found()


if __name__=='__main__':
    unittest.main()
