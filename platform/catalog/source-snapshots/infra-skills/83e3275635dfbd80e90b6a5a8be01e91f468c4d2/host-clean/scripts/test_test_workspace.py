import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import test_workspace as owner


class TestWorkspace(unittest.TestCase):
    def test_success_and_exception_remove_files(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(owner, 'workspace_root', return_value=Path(tmp)):
            for fail in (False, True):
                try:
                    with owner.workspace() as path:
                        (path / 'data').write_text('disposable')
                        if fail:
                            raise ValueError('test failed')
                except ValueError:
                    pass
                self.assertFalse(path.exists())

    def test_clean_preserves_live_lease_then_removes_orphan(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(owner, 'workspace_root', return_value=Path(tmp)):
            with owner.workspace() as path:
                (path / 'report').write_text('live')
                self.assertEqual(owner.clean(), {'removed': [], 'preserved': [path.name]})
            orphan = Path(tmp) / ('run-' + 'a' * 32)
            orphan.mkdir(); (orphan / '.lease').write_bytes(owner.LEASE_MARKER); (orphan / 'data').write_text('old')
            self.assertEqual(owner.clean(), {'removed': [orphan.name], 'preserved': []})
            self.assertFalse(orphan.exists())

    def test_open_child_file_prevents_cleanup_after_parent_lease_dies(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(owner, 'workspace_root', return_value=Path(tmp)):
            path = Path(tmp) / ('run-' + 'a' * 32)
            path.mkdir(); (path / '.lease').write_bytes(owner.LEASE_MARKER)
            child = subprocess.Popen([sys.executable, '-u', '-c',
                'import sys; f=open(sys.argv[1],"w"); print("ready",flush=True); sys.stdin.read()',
                str(path / 'data')], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            try:
                self.assertEqual(child.stdout.readline().strip(), 'ready')
                self.assertFalse(owner.remove_idle_directory(path))
                self.assertTrue((path / 'data').is_file())
                self.assertEqual(owner.clean()['preserved'], [path.name])
            finally:
                child.communicate('', timeout=10)
            self.assertEqual(owner.clean()['removed'], [path.name])

    def test_unknown_lease_does_not_block_other_idle_runs(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(owner, 'workspace_root', return_value=Path(tmp)):
            unknown = []
            for name in ('a', 'b'):
                path = Path(tmp) / ('run-' + name * 32)
                path.mkdir()
                unknown.append(path.name)
                if name == 'a':
                    (path / '.lease').symlink_to(Path(tmp) / 'missing')
                else:
                    (path / '.lease').mkdir()
            idle = Path(tmp) / ('run-' + 'c' * 32)
            idle.mkdir(); (idle / '.lease').write_bytes(owner.LEASE_MARKER)
            self.assertEqual(owner.clean(), {'removed': [idle.name], 'preserved': unknown})
            self.assertFalse(idle.exists())

    def test_symlink_is_preserved(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(owner, 'workspace_root', return_value=Path(tmp)):
            external = Path(tmp) / 'external'; external.mkdir(); (external / 'data').write_text('keep')
            link = Path(tmp) / ('run-' + 'b' * 32); link.symlink_to(external)
            self.assertEqual(owner.clean()['preserved'], [link.name])
            self.assertEqual((external / 'data').read_text(), 'keep')
            unknown = Path(tmp) / ('run-' + 'c' * 32)
            unknown.mkdir(); (unknown / '.lease').write_text('not owned')
            self.assertIn(unknown.name, owner.clean()['preserved'])

    def test_low_space_and_invalid_volume_never_run_command(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(owner, 'workspace_root', return_value=Path(tmp)), \
                patch.object(owner.shutil, 'disk_usage', return_value=type('Usage', (), {'free': 0})()):
            with self.assertRaisesRegex(RuntimeError, 'less than'):
                with owner.workspace():
                    self.fail('must not allocate')
            self.assertEqual(list(Path(tmp).glob('run-*')), [])
        with patch.object(owner, 'load_manifest', return_value={'mount_path':'/missing','volume_uuid':'v','container_uuid':'c'}), \
                patch.object(owner, 'verify_volume', side_effect=RuntimeError('unmounted')):
            with self.assertRaisesRegex(RuntimeError, 'unmounted'):
                owner.workspace_root()

    def test_command_uses_workspace_and_returns_failure(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(owner, 'workspace_root', return_value=Path(tmp)):
            code = owner.main(['run', '--', sys.executable, '-c',
                'import os,pathlib; p=pathlib.Path(os.environ["HOST_CLEAN_TEMP_DIR"]); '
                'assert os.environ["TMPDIR"]==str(p); (p/"output").write_text("test"); raise SystemExit(7)'])
            self.assertEqual(code, 7)
            self.assertEqual(list(Path(tmp).glob('run-*')), [])

    def test_interrupted_command_is_stopped_and_cleaned(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(owner, 'workspace_root', return_value=Path(tmp)):
            with self.assertRaises(KeyboardInterrupt):
                owner.main(['run', '--', sys.executable, '-c',
                    'import os,signal,time; os.kill(os.getppid(),signal.SIGTERM); time.sleep(30)'])
            self.assertEqual(list(Path(tmp).glob('run-*')), [])

    def test_unknown_process_status_preserves_directory(self):
        with patch.object(owner.subprocess, 'run', side_effect=subprocess.TimeoutExpired('lsof', 30)):
            self.assertTrue(owner.in_use(Path('/unused')))


if __name__ == '__main__':
    unittest.main()
