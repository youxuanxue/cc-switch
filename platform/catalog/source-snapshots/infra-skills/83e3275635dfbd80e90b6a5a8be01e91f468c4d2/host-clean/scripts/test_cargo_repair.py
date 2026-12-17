"""Repair protocol integration tests; APFS is simulated, Cargo and files are real."""
import json
import multiprocessing
from contextlib import contextmanager
import os
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

from cargo_boundary import artifact, implementation, install, loader, plan as readiness, provision, repair, runtime, state, targets
from test_cargo_activation import ActivationFixture
from test_cargo_boundary import BOOT, CONTAINER, VOLUME

NEW_VOLUME = '17a8d8d4-5762-4e02-86a4-842908d8a2fb'


class RepairFixture(ActivationFixture):
    def setUp(self):
        # Install a real, immutable predecessor so repair must stage and switch
        # a different runtime. Only the predecessor's comment differs.
        original = implementation.snapshot
        def predecessor(scripts):
            result = original(scripts)
            return implementation.RuntimeSnapshot(tuple(
                (name, raw + b'\n# Previous installed revision.\n' if name == 'cargo_boundary/runtime.py' else raw)
                for name, raw in result.files))
        with patch.object(implementation, 'snapshot', predecessor):
            super().setUp()
        self.mount = self.home / 'volume'
        self.mount.mkdir(mode=0o700)
        self.workspace = self.home / 'source'
        (self.workspace / 'src').mkdir(parents=True)
        (self.workspace / 'Cargo.toml').write_text('[package]\nname="repair-test"\nversion="0.1.0"\nedition="2021"\n')
        (self.workspace / 'src/main.rs').write_text('fn main() { println!("repaired"); }\n')
        for patcher in (patch.object(loader, 'MOUNT_PATH', self.mount), patch.object(targets, 'verify_volume'),
                        patch.object(repair, 'verify_volume'), patch.object(state, 'boot_identity', return_value=BOOT),
                        patch.object(repair, 'old_entry_processes', return_value=[])):
            patcher.start()
            self.addCleanup(patcher.stop)
        p = provision.build_workspace_plan(self.root, self.mount, self.workspace, VOLUME, CONTAINER)
        provision.apply_workspace(p, approval=p.plan_id)
        self.identity = p.identity
        self.key = p.identity['workspace_id']
        self.owner = self.root / 'workspaces' / self.key
        self.output = self.mount / 'cargo/targets' / self.key
        self.activate()
        self.before = loader.read_state(self.root / 'installation.json')
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(('CARGO_', 'HOST_CLEAN_CARGO_', 'RUSTC', 'RUSTDOC', 'RUSTFLAGS'))}
        self.env['CARGO_HOME'] = str(self.home / '.cargo')

    def receipts(self, home, core, projects, **kwargs):
        return {check: {'schema': 1, 'check': check, 'binding_id': artifact.payload_digest(core),
                        'result': 'passed', 'observations': {'fixture_only': True}}
                for check in loader.REQUIRED_RECEIPTS}

    def make_plan(self):
        with patch.object(repair, 'qualify_all', self.receipts):
            return repair.build_repair_plan(self.home, [self.workspace], mount=self.mount,
                                            volume=self.core['volume'], toolchains=self.core['toolchains'])

    def apply(self, p):
        return repair.apply_repair_plan(p, approval=p.plan_id)

    def call(self, command='build', workspace=None):
        current = loader.read_state(self.root / 'installation.json')
        runtime = self.root / 'runtimes' / current['policy']['core']['runtime_digest']
        return loader.run_installed(self.home, [command, '--offline'], runtime_root=runtime,
                                    cwd=workspace or self.workspace, env=self.env)

    def interrupt_move(self, plan, number):
        original = repair._move
        count = 0
        def move(a, b):
            nonlocal count
            original(a, b)
            count += 1
            if count == number:
                raise OSError('injected interruption')
        with patch.object(repair, '_move', move), self.assertRaisesRegex(OSError, 'injected'):
            self.apply(plan)
        with self.assertRaisesRegex(state.BoundaryError, 'not-active'):
            loader.load_installed(self.home)


class RepairTests(RepairFixture):
    def test_readonly_plan_is_repeatable_and_wrong_approval_writes_nothing(self):
        before = {str(p): repair.fingerprint(p) for p in self.root.rglob('*') if p.is_file()}
        p = self.make_plan()
        self.assertEqual(self.make_plan().plan_id, p.plan_id)
        with self.assertRaisesRegex(state.BoundaryError, 'approval-mismatch'):
            repair.apply_repair_plan(p, approval='wrong')
        self.assertEqual({str(p): repair.fingerprint(p) for p in self.root.rglob('*') if p.is_file()}, before)

    def test_repair_runs_real_build_clean_rebuild_and_keeps_original_locks(self):
        locks = [self.owner / name for name in ('activity.lock', 'journal.lock')]
        previous = [repair.fingerprint(p) for p in locks]
        (self.workspace / 'target').symlink_to(self.output / 'target')
        p = self.make_plan()
        result = self.apply(p)
        self.assertEqual(result['workspaces'][0]['status'], 'ready')
        self.assertNotEqual(loader.read_state(self.root / 'installation.json')['generation'], self.before['generation'])
        self.assertNotEqual(loader.read_state(self.root / 'installation.json')['policy']['core']['runtime_digest'], self.core['runtime_digest'])
        version = subprocess.run([str(self.home / '.local/bin/cargo'), '--version'], cwd=self.workspace, env=self.env, capture_output=True, text=True)
        self.assertEqual(version.returncode, 0, version.stderr)
        self.assertTrue(version.stdout.startswith('cargo '))
        self.assertEqual(self.call(), 0)
        binary = self.output / 'target/debug/repair-test'
        self.assertEqual(subprocess.check_output([str(binary)], text=True).strip(), 'repaired')
        self.assertEqual(self.call('clean'), 0)
        self.assertFalse(binary.exists())
        self.assertEqual(self.call(), 0)
        self.assertEqual(subprocess.check_output([str(binary)], text=True).strip(), 'repaired')
        self.assertEqual([repair.fingerprint(p) for p in locks], previous)
        self.assertEqual(self.apply(p), result)
        self.assertEqual(subprocess.check_output([str(self.workspace / 'target/debug/repair-test')], text=True).strip(), 'repaired')
        self.assertEqual(os.readlink(self.workspace / 'target'), str(self.output / 'target'))

    def test_busy_and_unfinished_workspaces_preserve_ownership(self):
        p = self.make_plan()
        old = repair.fingerprint(self.owner / 'workspace.json')
        with state.WorkspaceState(self.root, self.identity) as owned, owned.activity(exclusive=True):
            with self.assertRaises((BlockingIOError, state.BoundaryError)):
                self.apply(p)
        self.assertEqual(repair.fingerprint(self.owner / 'workspace.json'), old)
        # A failed preflight did not close admission or create repair intent.
        self.assertEqual(loader.read_state(self.root / 'installation.json'), self.before)
        with state.WorkspaceState(self.root, self.identity) as owned, owned.activity():
            record = owned.start()
        with self.assertRaisesRegex(state.BoundaryError, 'unfinished-task'):
            self.apply(p)
        with state.WorkspaceState(self.root, self.identity) as owned:
            self.assertEqual(owned.records(), [record])

    def test_input_and_workspace_drift_reject_without_closing_admission(self):
        p = self.make_plan()
        (self.owner / 'tasks').rename(self.home / 'previous-tasks')
        (self.owner / 'tasks').mkdir(mode=0o700)
        with self.assertRaisesRegex(state.BoundaryError, 'stable-state-replaced|workspace-changed'):
            self.apply(p)
        self.assertEqual(loader.read_state(self.root / 'installation.json'), self.before)

    def test_old_entry_must_exit_before_any_owner_replacement(self):
        p = self.make_plan()
        old = repair.fingerprint(self.owner / 'workspace.json')
        with patch.object(repair, 'old_entry_processes', return_value=[42]):
            with self.assertRaisesRegex(state.BoundaryError, 'old-entry-still-running'):
                self.apply(p)
        self.assertEqual(repair.fingerprint(self.owner / 'workspace.json'), old)
        self.assertEqual(loader.read_state(self.root / 'installation.json')['status'], 'repairing')
        self.assertEqual(self.apply(p)['status'], 'repaired')

    def test_journal_cannot_redirect_a_write(self):
        p = self.make_plan()
        self.interrupt_move(p, 1)
        path = self.root / repair.JOURNAL
        journal = loader.read_state(path)
        foreign = self.home / 'keep'
        foreign.write_text('outside-approved-set')
        journal['writes'][0]['path'] = str(foreign)
        install.atomic_file(path, install.encoded(journal), 0o600, install.file_state(path)[0])
        with self.assertRaisesRegex(state.BoundaryError, 'journal-step-invalid'):
            self.apply(p)
        self.assertEqual(foreign.read_text(), 'outside-approved-set')

    def test_rollback_refuses_external_modifications(self):
        p = self.make_plan()
        self.interrupt_move(p, 2)
        owner = self.owner / 'workspace.json'
        owner.write_text('{"external":true}')
        with self.assertRaisesRegex(state.BoundaryError, 'file-changed'):
            repair.rollback_repair_plan(p, approval=p.plan_id)
        self.assertEqual(owner.read_text(), '{"external":true}')
        self.assertEqual(loader.read_state(self.root / 'installation.json')['status'], 'repairing')

    def test_migrated_workspace_builds_while_missing_historical_owner_stays_blocked(self):
        other = self.home / 'historical'
        (other / 'src').mkdir(parents=True)
        (other / 'Cargo.toml').write_bytes((self.workspace / 'Cargo.toml').read_bytes())
        (other / 'src/main.rs').write_bytes((self.workspace / 'src/main.rs').read_bytes())
        self.assertEqual(self.call(workspace=other), 0)
        other_identity = state.workspace_identity(other, VOLUME)
        other_key = other_identity['workspace_id']
        other_output = self.mount / 'cargo/targets' / other_key
        other_output.rename(self.home / 'preserved-historical-output')
        saved_other = loader.read_state(self.root / 'installation.json')['workspaces'][other_key]
        old_locks = {str(p): repair.fingerprint(p) for p in (self.root / 'workspaces' / other_key).glob('*.lock')}
        volume = dict(self.core['volume'], volume_uuid=NEW_VOLUME)
        with patch.object(repair, 'migration_evidence', return_value={'kind': 'fixture-migration'}), \
                patch.object(repair, 'qualify_all', self.receipts):
            p = repair.build_repair_plan(self.home, [self.workspace], mount=self.mount,
                                        volume=volume, toolchains=self.core['toolchains'])
            result = self.apply(p)
        self.assertEqual({x['workspace_id']: x['status'] for x in result['workspaces']},
                         {self.key: 'ready', other_key: 'blocked'})
        self.assertEqual(self.call(), 0)
        for command in ('build', 'clean'):
            with self.assertRaises(state.BoundaryError):
                self.call(command, workspace=other)
        self.assertFalse(other_output.exists())
        self.assertEqual(loader.read_state(self.root / 'installation.json')['workspaces'][other_key], saved_other)
        self.assertEqual({path: repair.fingerprint(Path(path)) for path in old_locks}, old_locks)
        with patch.object(readiness, 'verify_volume'):
            report = readiness.cargo_status(self.home)
        self.assertEqual(report['status'], 'degraded')
        self.assertEqual({x['workspace_id']: x['status'] for x in report['workspaces']},
                         {self.key: 'ready', other_key: 'blocked'})

    def test_waiting_old_generation_rejects_before_task_or_target_writes(self):
        p = self.make_plan()
        ctx = multiprocessing.get_context('fork')
        ready, proceed, attempted = (ctx.Event() for _ in range(3))
        result = ctx.Queue()
        child = ctx.Process(target=waiting_invocation,
                            args=(self.home, self.root, self.mount, self.identity, ready, proceed, attempted, result))
        child.start()
        self.addCleanup(lambda: child.kill() if child.is_alive() else None)
        self.assertTrue(ready.wait(10))
        original = repair._locked_workspaces
        @contextmanager
        def locked(plan, journal):
            with original(plan, journal):
                proceed.set()
                self.assertTrue(attempted.wait(10))
                yield
        with patch.object(repair, '_locked_workspaces', locked):
            self.apply(p)
        child.join(10)
        self.assertEqual(child.exitcode, 0)
        self.assertEqual(result.get(timeout=2), 'cargo-installation-generation-changed')
        self.assertEqual(list((self.owner / 'tasks').iterdir()), [])
        self.assertFalse((self.output / 'target').exists())

    def test_completed_commit_is_recoverable_but_cannot_rollback(self):
        p = self.make_plan()
        original = repair.atomic_file
        def write(path, raw, *args):
            original(path, raw, *args)
            if path.name == 'installation.json' and json.loads(raw).get('status') == 'active':
                raise OSError('committed interruption')
        with patch.object(repair, 'atomic_file', write), self.assertRaisesRegex(OSError, 'committed'):
            self.apply(p)
        with self.assertRaisesRegex(state.BoundaryError, 'already-committed'):
            repair.rollback_repair_plan(p, approval=p.plan_id)
        self.assertEqual(self.apply(p)['status'], 'repaired')
        self.assertEqual(self.call(), 0)

    def test_volume_changed_while_waiting_refuses_before_starting_a_task(self):
        from cargo_boundary import dispatch
        original = dispatch.run_task
        def changed(*args, **kwargs):
            with patch.object(targets, 'verify_volume', side_effect=state.BoundaryError('volume-changed')):
                return original(*args, **kwargs)
        with patch.object(dispatch, 'run_task', changed), \
                patch.object(state.WorkspaceState, 'start', side_effect=AssertionError('premature task mutation')):
            with self.assertRaisesRegex(state.BoundaryError, 'volume-changed'):
                self.call()
        self.assertEqual(list((self.owner / 'tasks').iterdir()), [])
        self.assertFalse((self.output / 'target').exists())

    def test_stale_reclaim_does_not_retire_old_boot_records(self):
        from test_cargo_boundary import NEXT_BOOT
        with state.WorkspaceState(self.root, self.identity) as owned, owned.activity():
            record = owned.start()
        with state.WorkspaceState(self.root, self.identity) as owned:
            with patch.object(state, 'boot_identity', return_value=NEXT_BOOT), \
                    patch.object(targets, 'verify_volume', side_effect=state.BoundaryError('cache-volume-unavailable-or-changed')):
                with self.assertRaisesRegex(state.BoundaryError, 'cache-volume-unavailable-or-changed'):
                    runtime.reclaim_workspace(owned, targets.TargetStore(self.mount, CONTAINER, self.identity))
            self.assertEqual(owned.records(), [record])

    def test_missing_source_is_blocked_in_doctor(self):
        self.workspace.rename(self.home / 'preserved-source')
        with patch.object(readiness, 'verify_volume'):
            report = readiness.cargo_status(self.home)
        self.assertEqual(report['status'], 'degraded')
        self.assertEqual(report['workspaces'][0]['reason'], 'workspace-source-missing')

    def test_missing_source_reclaim_deletes_outputs_after_tasks_settle(self):
        self.assertEqual(self.call(), 0)
        binary = self.output / 'target/debug/repair-test'
        self.assertTrue(binary.is_file())
        with state.WorkspaceState(self.root, self.identity) as owned, owned.activity():
            record = owned.start()
        self.workspace.rename(self.home / 'preserved-source')
        with state.WorkspaceState(self.root, self.identity) as owned:
            # Same-boot unfinished task still blocks reclaim.
            self.assertEqual(
                runtime.reclaim_workspace(owned, targets.TargetStore(self.mount, CONTAINER, self.identity)),
                'unfinished-task')
            self.assertEqual(owned.records(), [record])
            self.assertTrue(binary.is_file())
        with state.WorkspaceState(self.root, self.identity) as owned, owned.activity(exclusive=True):
            owned.retire(record)
        with state.WorkspaceState(self.root, self.identity) as owned:
            self.assertEqual(
                runtime.reclaim_workspace(owned, targets.TargetStore(self.mount, CONTAINER, self.identity)),
                'reclaimed')
        self.assertFalse(self.output.exists())

    def test_repair_retires_missing_source_workspace_by_default(self):
        other = self.home / 'historical'
        (other / 'src').mkdir(parents=True)
        (other / 'Cargo.toml').write_bytes((self.workspace / 'Cargo.toml').read_bytes())
        (other / 'src/main.rs').write_bytes((self.workspace / 'src/main.rs').read_bytes())
        self.assertEqual(self.call(workspace=other), 0)
        other_identity = state.workspace_identity(other, VOLUME)
        other_key = other_identity['workspace_id']
        other_output = self.mount / 'cargo/targets' / other_key
        self.assertTrue(other_output.exists())
        other.rename(self.home / 'removed-historical-source')
        with patch.object(repair, 'qualify_all', self.receipts):
            p = repair.build_repair_plan(self.home, [self.workspace], mount=self.mount,
                                        volume=self.core['volume'], toolchains=self.core['toolchains'])
        actions = {row['workspace']: row['action'] for row in p.payload()['workspaces']}
        self.assertEqual(actions[str(self.workspace)], 'repair')
        self.assertEqual(actions[str(other_identity['workspace'])], 'retire')
        self.assertEqual(p.payload()['retired'], [other_key])
        result = self.apply(p)
        self.assertEqual({x['workspace_id']: x['status'] for x in result['workspaces']},
                         {self.key: 'ready'})
        self.assertNotIn(other_key, loader.read_state(self.root / 'installation.json')['workspaces'])
        self.assertFalse(other_output.exists())
        self.assertFalse((self.root / 'workspaces' / other_key).exists())
        with patch.object(readiness, 'verify_volume'):
            report = readiness.cargo_status(self.home)
        self.assertEqual(report['status'], 'ok')

    def test_retire_only_plan_without_selected_projects(self):
        other = self.home / 'historical'
        (other / 'src').mkdir(parents=True)
        (other / 'Cargo.toml').write_bytes((self.workspace / 'Cargo.toml').read_bytes())
        (other / 'src/main.rs').write_bytes((self.workspace / 'src/main.rs').read_bytes())
        self.assertEqual(self.call(workspace=other), 0)
        other_identity = state.workspace_identity(other, VOLUME)
        other_key = other_identity['workspace_id']
        other_output = self.mount / 'cargo/targets' / other_key
        other.rename(self.home / 'removed-historical-source')
        with patch.object(repair, 'qualify_all', self.receipts):
            p = repair.build_repair_plan(self.home, [], mount=self.mount,
                                        volume=self.core['volume'], toolchains=self.core['toolchains'])
        self.assertEqual(p.data['selected'], [])
        self.assertEqual(p.payload()['retired'], [other_key])
        self.assertEqual(p.payload()['projects'], [])
        actions = {row['workspace']: row['action'] for row in p.payload()['workspaces']}
        self.assertEqual(actions[str(self.workspace)], 'preserve')
        self.assertEqual(actions[str(other_identity['workspace'])], 'retire')
        result = self.apply(p)
        self.assertEqual({x['workspace_id']: x['status'] for x in result['workspaces']},
                         {self.key: 'ready'})
        self.assertNotIn(other_key, loader.read_state(self.root / 'installation.json')['workspaces'])
        self.assertFalse(other_output.exists())
        self.assertTrue(self.output.exists())
        self.assertEqual(self.call(), 0)

    def test_symlink_source_is_blocked_by_diagnosis_execution_and_reclaim(self):
        from cargo_boundary import admission
        moved = self.home / 'preserved-source'
        self.workspace.rename(moved)
        self.workspace.symlink_to(moved, target_is_directory=True)
        policy, installed = loader.load_installation(self.home)
        health = admission.workspace_health(policy, installed['workspaces'])
        self.assertEqual(health[0]['status'], 'blocked')
        with self.assertRaisesRegex(state.BoundaryError, 'workspace-source-unavailable'):
            admission.verify_workspace_layout(policy, self.identity)
        with state.WorkspaceState(self.root, self.identity) as owned:
            with self.assertRaisesRegex(state.BoundaryError, 'workspace-source-unavailable'):
                runtime.reclaim_workspace(owned, targets.TargetStore(self.mount, CONTAINER, self.identity))

    def test_changed_target_lock_is_not_rebound_but_historical_drift_is_preserved(self):
        path = self.root / 'workspace-provisions' / (self.key + '.json')
        saved = loader.read_state(path)
        saved['layout']['activity'][0] += 1
        install.atomic_file(path, install.encoded(saved), 0o600, install.file_state(path)[0])
        with self.assertRaisesRegex(state.BoundaryError, 'stable-state-replaced'):
            self.make_plan()
        self.assertEqual(loader.read_state(self.root / 'installation.json'), self.before)

    def test_completed_migration_requires_matching_journal_manifest_and_old_volume(self):
        from go_boundary.model import migration_journal_path, QUOTA_BYTES, LEGACY_QUOTA_BYTES
        path = migration_journal_path(self.home)
        journal = {'schema_version': 1, 'stage': 'complete', 'plan_id': 'a' * 20,
                   'source_volume_uuid': VOLUME, 'new_volume_uuid': NEW_VOLUME,
                   'source_quota_bytes': LEGACY_QUOTA_BYTES, 'target_quota_bytes': QUOTA_BYTES}
        install.atomic_file(path, install.encoded(journal), 0o600, {'kind': 'absent'})
        manifest = {'volume_uuid': NEW_VOLUME, 'container_uuid': CONTAINER,
                    'mount_path': str(self.mount), 'quota_bytes': QUOTA_BYTES}
        old = {'volume_uuid': VOLUME, 'mounted': False, 'encrypted': True, 'quota_bytes': LEGACY_QUOTA_BYTES}
        before, after = self.core['volume'], dict(self.core['volume'], volume_uuid=NEW_VOLUME)
        with patch.object(repair, 'load_manifest', return_value=manifest), patch.object(repair, 'probe_volume', return_value=old):
            evidence = repair.migration_evidence(self.home, before, after, self.mount)
            self.assertEqual(evidence['kind'], 'completed-migration')
            self.assertEqual(evidence['marker'], {'kind': 'absent'})
            with patch.object(repair, 'load_manifest', return_value=dict(manifest, volume_uuid=VOLUME)):
                with self.assertRaisesRegex(state.BoundaryError, 'transition-unproven'):
                    repair.migration_evidence(self.home, before, after, self.mount)
            with patch.object(repair, 'probe_volume', return_value=dict(old, mounted=True)):
                with self.assertRaisesRegex(state.BoundaryError, 'rollback-volume-unverified'):
                    repair.migration_evidence(self.home, before, after, self.mount)
            marker = self.mount / ('.host-clean-migration-' + journal['plan_id'])
            marker.write_text('foreign-marker')
            marker.chmod(0o600)
            with self.assertRaisesRegex(state.BoundaryError, 'marker-invalid'):
                repair.migration_evidence(self.home, before, after, self.mount)

    def test_pending_repair_cannot_be_bypassed_with_uninstall(self):
        from cargo_boundary.orchestration import uninstall
        p = self.make_plan()
        self.interrupt_move(p, 1)
        before = (self.root / 'installation.json').read_bytes()
        with self.assertRaisesRegex(state.BoundaryError, 'pending-use-resume-or-rollback'):
            uninstall(self.home, approval=self.before['plan_id'])
        self.assertEqual((self.root / 'installation.json').read_bytes(), before)
        self.assertEqual(self.apply(p)['status'], 'repaired')

    def test_cli_resumes_interrupted_repair_without_replanning(self):
        from cargo_boundary import cli
        from contextlib import redirect_stdout
        import io
        p = self.make_plan()
        self.interrupt_move(p, 1)
        output = io.StringIO()
        with redirect_stdout(output), patch.object(cli, 'build_install_plan', side_effect=AssertionError('must use saved plan')):
            code = cli.main(['install', '--home', str(self.home), '--approve', p.plan_id, '--json'])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(output.getvalue())['status'], 'repaired')

    def test_launcher_switch_interruption_can_rollback_original_link(self):
        p = self.make_plan()
        link = self.home / '.local/bin/cargo'
        before = os.readlink(link)
        original = repair._switch_link
        def switch(*args):
            original(*args)
            raise OSError('injected link interruption')
        with patch.object(repair, '_switch_link', switch), self.assertRaisesRegex(OSError, 'injected'):
            self.apply(p)
        self.assertNotEqual(os.readlink(link), before)
        self.assertEqual(repair.rollback_repair_plan(p, approval=p.plan_id)['status'], 'rolled-back')
        self.assertEqual(os.readlink(link), before)
        self.assertEqual(loader.read_state(self.root / 'installation.json'), self.before)


def waiting_invocation(home, root, mount, identity, ready, proceed, attempted, result):
    # Open the state before repair and really wait on the stable activity lock.
    before = loader.read_state(root / 'installation.json')
    def validate():
        current = loader.read_state(root / 'installation.json')
        if current['generation'] != before['generation']:
            raise state.BoundaryError('cargo-installation-generation-changed')
    with state.WorkspaceState(root, identity) as owned:
        ready.set()
        if not proceed.wait(10):
            raise TimeoutError('repair never acquired locks')
        attempted.set()
        try:
            runtime.run_task(owned, targets.TargetStore(mount, CONTAINER, identity), ['/usr/bin/true'],
                             cwd=Path(identity['workspace']), env={}, before_start=validate)
        except state.BoundaryError as exc:
            result.put(str(exc))
        else:
            result.put('unexpectedly-started')


# Exercise both rename gaps for every mutable file, with a fresh installation each time.
def recovery_case(number, rollback):
    def test(self):
        p = self.make_plan()
        files = {path: repair.fingerprint(Path(path)) for item in p.data['workspaces'].values() for path in item['files']}
        self.interrupt_move(p, number)
        resumed = repair.resume_repair_plan(self.home, approval=p.plan_id)
        if rollback:
            self.assertEqual(repair.rollback_repair_plan(resumed, approval=p.plan_id)['status'], 'rolled-back')
            self.assertEqual(loader.read_state(self.root / 'installation.json'), self.before)
            self.assertEqual({path: repair.fingerprint(Path(path)) for path in files}, files)
            self.assertEqual(repair.rollback_repair_plan(resumed, approval=p.plan_id)['status'], 'rolled-back')
        else:
            self.assertEqual(self.apply(resumed)['status'], 'repaired')
            self.assertEqual(self.call(), 0)
    return test

for n in range(1, 9):
    setattr(RepairTests, f'test_resume_after_move_{n}', recovery_case(n, False))
    setattr(RepairTests, f'test_rollback_after_move_{n}', recovery_case(n, True))


def saved_journal_case(number):
    def test(self):
        p = self.make_plan()
        original = repair._save
        count = 0
        def save(plan, journal):
            nonlocal count
            original(plan, journal)
            count += 1
            if count == number:
                raise OSError('injected journal interruption')
        with patch.object(repair, '_save', save), self.assertRaisesRegex(OSError, 'injected'):
            self.apply(p)
        resumed = repair.resume_repair_plan(self.home, approval=p.plan_id)
        self.assertEqual(self.apply(resumed)['status'], 'repaired')
        self.assertEqual(self.call(), 0)
    return test


def interrupted_rollback_case(number):
    def test(self):
        p = self.make_plan()
        original_files = {path: repair.fingerprint(Path(path)) for item in p.data['workspaces'].values() for path in item['files']}
        self.interrupt_move(p, 8)
        original = repair._move
        count = 0
        def move(*args):
            nonlocal count
            original(*args)
            count += 1
            if count == number:
                raise OSError('injected rollback interruption')
        with patch.object(repair, '_move', move), self.assertRaisesRegex(OSError, 'injected'):
            repair.rollback_repair_plan(p, approval=p.plan_id)
        self.assertEqual(repair.rollback_repair_plan(p, approval=p.plan_id)['status'], 'rolled-back')
        self.assertEqual({path: repair.fingerprint(Path(path)) for path in original_files}, original_files)
        self.assertEqual(loader.read_state(self.root / 'installation.json'), self.before)
    return test

for n in range(1, 7):
    setattr(RepairTests, f'test_resume_after_journal_save_{n}', saved_journal_case(n))
for n in range(1, 9):
    setattr(RepairTests, f'test_interrupted_rollback_move_{n}', interrupted_rollback_case(n))


if __name__ == '__main__':
    unittest.main()
