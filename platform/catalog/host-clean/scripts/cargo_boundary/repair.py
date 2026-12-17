"""Approved, resumable repair of an existing Cargo installation.

The global refusal configuration is never removed. Metadata replacements retain
original files beside their destinations, including their inodes, until rollback
is no longer needed. The active generation is the sole commit point.
"""
from __future__ import annotations

from contextlib import ExitStack, contextmanager
import fcntl
import re
from dataclasses import dataclass
import json
import os
from pathlib import Path
import stat
import subprocess
import uuid

from go_boundary.manifest import load_manifest
from go_boundary.model import MOUNT_PATH, QUOTA_BYTES, migration_journal_path
from go_boundary.probe import probe_volume
from . import entry
from .activation import implementation_digest as activation_digest
from .admission import validate_ledger, verify_workspace, verify_workspace_layout, workspace_health
from .artifact import payload_digest, verify_artifact
from .dispatch import DispatchPolicy, Toolchains, binary_digest, check_compatibility_target
from .implementation import snapshot, stage_runtime_locked
from .install import atomic_file, encoded, ensure_directory, file_state, install_lock
from .launcher import implementation_digest as launcher_digest
from .loader import (activation_id, load_installation, qualified_quality_tools, read_state, validate_core,
                     verify_configuration, verify_receipts)
from .orchestration import detect_toolchains, detect_volume
from .provision import directory_identity, workspace_layout
from .qualification import qualify_all
from .state import (BoundaryError, MAX_STATE_BYTES, STATE_RELATIVE, WorkspaceState,
                    canonical_uuid, open_directory, private_directory, private_file, same_inode,
                    verify_workspace_source)
from .targets import TargetStore, verify_volume

JOURNAL = "repair.json"
STABLE_LAYOUT = ("state", "tasks", "activity", "journal", "state-owner")
MISSING_SOURCE = "workspace-source-missing"


def _workspace_action(key: str, item: dict, selected: list[str]) -> str:
    if key in selected:
        return "repair"
    if item.get("reason") == MISSING_SOURCE:
        return "retire"
    return "preserve"


def _retired_keys(workspaces: dict, selected: list[str]) -> list[str]:
    return sorted(key for key, item in workspaces.items()
                  if _workspace_action(key, item, selected) == "retire")


def source_digest(scripts: Path) -> str:
    files = {}
    for p in sorted(scripts.glob('cargo_boundary/*.py')):
        files[str(p.relative_to(scripts))] = file_state(p)[0]
    for p in sorted(scripts.glob('go_boundary/*.py')):
        files[str(p.relative_to(scripts))] = file_state(p)[0]
    return payload_digest(files)


def fingerprint(path: Path) -> dict:
    observed, _ = file_state(path)
    if observed['kind'] == 'absent':
        return observed
    info = path.lstat()
    return dict(observed, device=info.st_dev, inode=info.st_ino,
                parent=list(directory_identity(path.parent)))


def policy_for(home: Path, core: dict, mount: Path) -> DispatchPolicy:
    config = verify_configuration(home, core)
    tc = core['toolchains']
    return DispatchPolicy(config, Toolchains(home / '.cargo/bin/cargo', home / '.cargo/bin/rustup',
                          tc['launcher_sha256'], tuple(tuple(v) for v in tc['binaries'])),
                          home / STATE_RELATIVE, mount, core['volume']['volume_uuid'],
                          core['volume']['container_uuid'])


def verify_old(home: Path, installed: dict, mount: Path) -> DispatchPolicy:
    if (set(installed) != {'schema', 'status', 'generation', 'plan_id', 'activation_digest', 'policy', 'workspaces'}
            or type(installed['schema']) is not int or installed['schema'] != 1 or installed['status'] != 'active'
            or activation_id(installed['policy'], installed['activation_digest']) != installed['plan_id']):
        raise BoundaryError('cargo-repair-installation-invalid')
    canonical_uuid(installed['generation'])
    core = installed['policy']['core']
    validate_core(home, core)
    verify_artifact(home / STATE_RELATIVE / 'runtimes' / core['runtime_digest'], core['runtime_digest'])
    verify_receipts(home / STATE_RELATIVE, installed['policy'])
    entry.verify_launcher(home, core)
    if binary_digest(Path(core['python']['path'])) != core['python']['sha256']:
        raise BoundaryError('cargo-repair-interpreter-changed')
    if binary_digest(home / '.cargo/bin/rustup') != core['toolchains']['launcher_sha256']:
        raise BoundaryError('cargo-repair-native-launcher-changed')
    result = policy_for(home, core, mount)
    validate_ledger(result, installed['workspaces'], allow_stale_volume=True)
    return result


def migration_evidence(home: Path, before: dict, after: dict, mount: Path) -> dict:
    verify_volume(mount, after['volume_uuid'], after['container_uuid'])
    if before == after:
        return {'kind': 'same-volume'}
    manifest = load_manifest(home)
    journal = read_state(migration_journal_path(home))
    if (before['container_uuid'] != after['container_uuid'] or journal.get('stage') != 'complete'
            or canonical_uuid(journal.get('source_volume_uuid')) != before['volume_uuid']
            or canonical_uuid(journal.get('new_volume_uuid')) != after['volume_uuid']
            or canonical_uuid(manifest['volume_uuid']) != after['volume_uuid']
            or canonical_uuid(manifest['container_uuid']) != after['container_uuid']
            or manifest['mount_path'] != str(mount) or manifest['quota_bytes'] != QUOTA_BYTES
            or journal.get('target_quota_bytes') != QUOTA_BYTES):
        raise BoundaryError('cargo-repair-volume-transition-unproven')
    old = probe_volume(before['volume_uuid'])
    if (str(old.get('volume_uuid', '')).lower() != before['volume_uuid'] or old.get('mounted') is not False
            or not old.get('encrypted') or old.get('quota_bytes') != journal.get('source_quota_bytes')):
        raise BoundaryError('cargo-repair-rollback-volume-unverified')
    marker = mount / ('.host-clean-migration-' + str(journal['plan_id']))
    # The durable complete journal is the transition record. A temporary copy
    # marker may be absent after completion; if retained, it must still match.
    if os.path.lexists(marker) and file_state(marker)[1] != (str(journal['plan_id']) + '\n').encode('ascii'):
        raise BoundaryError('cargo-repair-migration-marker-invalid')
    return {'kind': 'completed-migration', 'journal': journal,
            'manifest_sha256': payload_digest(manifest), 'marker': fingerprint(marker)}


def inspect_workspace(policy: DispatchPolicy, entry_value: dict) -> dict:
    identity = entry_value['identity']
    key = identity['workspace_id']
    state_path = policy.state_root / 'workspaces' / key
    journal_path = policy.state_root / 'workspace-provisions' / (key + '.json')
    journal = read_state(journal_path)
    saved = journal.get('plan', {})
    if (journal.get('stage') != 'ready' or entry_value['stage'] != 'ready'
            or saved.get('identity') != identity or journal.get('plan_id') != payload_digest(saved)
            or saved.get('state_root') != str(policy.state_root) or saved.get('mount') != str(policy.mount)
            or saved.get('container_uuid') != policy.container_uuid):
        raise BoundaryError('cargo-repair-workspace-journal-invalid')
    with WorkspaceState(policy.state_root, identity) as owned, owned.activity(blocking=False):
        if owned.records():
            raise BoundaryError('cargo-repair-unfinished-task')
    output = policy.mount / 'cargo/targets' / key
    result = {'entry': entry_value, 'journal': journal, 'files': {}, 'layout': {}, 'reason': None}
    for name, path in (('state', state_path), ('tasks', state_path / 'tasks')):
        result['layout'][name] = list(directory_identity(path, private=True))
    for name, path in (('activity', state_path / 'activity.lock'), ('journal', state_path / 'journal.lock'),
                       ('state-owner', state_path / 'workspace.json')):
        result['files'][str(path)] = fingerprint(path)
        f = result['files'][str(path)]
        if f['kind'] != 'file':
            raise BoundaryError('cargo-repair-stable-state-missing')
        result['layout'][name] = [f['device'], f['inode']]
    if any(journal['layout'].get(k) != result['layout'][k] for k in STABLE_LAYOUT):
        result['reason'] = 'cargo-repair-stable-state-replaced'
    result['files'][str(journal_path)] = fingerprint(journal_path)
    source = Path(identity['workspace'])
    try:
        verify_workspace_source(identity)
    except BoundaryError as exc:
        if str(exc) != 'workspace-source-missing':
            raise
        # Missing source always retires: layout/device drift must not mask reclaim.
        result['reason'] = MISSING_SOURCE
    if not os.path.lexists(output):
        result['reason'] = result['reason'] or 'workspace-output-owner-missing'
    else:
        if read_state(output / 'workspace.json') != identity:
            raise BoundaryError('cargo-repair-output-identity-changed')
        result['layout'] = workspace_layout(policy.state_root, policy.mount, policy.container_uuid, identity)
        result['files'][str(output / 'workspace.json')] = fingerprint(output / 'workspace.json')
    if source.exists():
        check_compatibility_target(source, output / 'target')
        result['source_inode'] = list(directory_identity(source))
        link = source / 'target'
        result['compatibility_link'] = os.readlink(link) if link.is_symlink() else None
    return result


@dataclass(frozen=True)
class RepairPlan:
    home: Path
    scripts_root: Path
    payload_json: str

    @property
    def data(self) -> dict:
        return json.loads(self.payload_json)

    @property
    def plan_id(self) -> str:
        return payload_digest(self.data)

    def payload(self) -> dict:
        d = self.data
        selected = d['selected']
        effects = ['briefly-refuse-new-cargo-tasks', 'preserve-stable-locks-and-task-records',
                   'retain-original-metadata-for-rollback']
        if d['retired']:
            effects.extend(['retire-missing-source-workspaces', 'delete-retired-workspace-outputs'])
        else:
            effects.append('no-cache-or-volume-deletion')
        return {'plan_kind': 'repair', 'plan_id': self.plan_id, 'projects': d['projects'],
                'volume': {'before': d['before']['policy']['core']['volume'], 'after': d['core']['volume']},
                'toolchains': {'before': d['before']['policy']['core']['toolchains'], 'after': d['core']['toolchains'], 'unregistered_preserved': d['unqualified_toolchains']},
                'runtime': {'before': d['before']['policy']['core']['runtime_digest'], 'after': d['core']['runtime_digest']},
                'workspaces': [{'workspace': item['entry']['identity']['workspace'],
                                'action': _workspace_action(key, item, selected),
                                'reason': item['reason'] or (
                                    None if key in selected
                                    else ('outside-requested-scope'
                                          if _workspace_action(key, item, selected) == 'preserve'
                                          else MISSING_SOURCE))}
                               for key, item in d['workspaces'].items()],
                'retired': list(d['retired']),
                'effects': effects,
                'receipt_ids': {k: payload_digest(v) for k, v in d['receipts'].items()}}


def build_repair_plan(home: Path, projects: list[Path], *, scripts_root: Path | None = None,
                      mount: Path = MOUNT_PATH, volume: dict | None = None,
                      toolchains: dict | None = None) -> RepairPlan:
    home = home.expanduser().resolve(strict=True)
    scripts = (scripts_root or Path(__file__).parent.parent).resolve(strict=True)
    root = home / STATE_RELATIVE
    old = read_state(root / 'installation.json')
    old_policy = verify_old(home, old, mount)
    old_core = old['policy']['core']
    new_volume = volume or detect_volume(mount)
    transition = migration_evidence(home, old_core['volume'], new_volume, mount)
    inventory = {key: inspect_workspace(old_policy, item) for key, item in sorted(old['workspaces'].items())}
    roots = sorted({str(p.expanduser().resolve(strict=True)) for p in projects})
    selected = []
    for requested in roots:
        matches = [key for key, item in inventory.items()
                   if item['entry']['identity']['workspace'] in (requested, str(Path(requested) / 'src-tauri'))]
        if len(matches) != 1:
            raise BoundaryError('cargo-repair-project-not-registered')
        key = matches[0]
        if inventory[key]['reason']:
            raise BoundaryError(inventory[key]['reason'])
        if inventory[key]['entry']['identity']['volume_uuid'] != old_core['volume']['volume_uuid']:
            raise BoundaryError('cargo-repair-workspace-migration-chain-unknown')
        selected.append(key)
    selected = sorted(set(selected))
    retired = _retired_keys(inventory, selected)
    if not selected and not retired:
        raise BoundaryError('cargo-repair-project-scope-empty')
    detected = toolchains or detect_toolchains(home)
    candidates = Toolchains(home / '.cargo/bin/cargo', home / '.cargo/bin/rustup',
                           detected['launcher_sha256'], tuple(tuple(v) for v in detected['binaries']))
    selected_toolchains = {k: list(candidates.check(None, Path(inventory[k]['entry']['identity']['workspace']), dict(os.environ)))
                           for k in selected}
    # Repair existing grants and the explicitly requested projects. Merely
    # finding an unrelated old toolchain does not authorize enrolling it.
    # Retire-only plans keep the previously qualified toolchain set.
    requested_paths = {v[0] for v in old_core['toolchains']['binaries']} | {v[0] for v in selected_toolchains.values()}
    qualified = dict(detected, binaries=[v for v in detected['binaries'] if v[0] in requested_paths])
    unqualified = [v for v in detected['binaries'] if v[0] not in requested_paths]
    core = dict(old_core, volume=new_volume, toolchains=qualified,
                runtime_digest=snapshot(scripts).digest)
    validate_core(home, core)
    implementation = source_digest(scripts)
    receipts = qualify_all(home, core, [Path(inventory[k]['entry']['identity']['workspace']) for k in selected],
                           mount=mount, verify=False)
    config = verify_configuration(home, old_core)
    inputs = {str(p): fingerprint(p) for p in (config.global_config, config.managed_include, config.blocked,
              root / 'config-install/journal.json', root / 'config-install.lock', root / entry.JOURNAL)}
    data = {'schema': 1, 'kind': 'cargo-repair', 'home': str(home), 'mount': str(mount),
            'implementation': implementation, 'before': old, 'core': core, 'transition': transition,
            'workspaces': inventory, 'selected': selected, 'retired': retired, 'projects': roots,
            'selected_toolchains': selected_toolchains, 'unqualified_toolchains': unqualified,
            'inputs': inputs, 'launcher_before': entry.read_record(home), 'prior_journal': fingerprint(root / JOURNAL),
            'config_snapshots': {k: old_policy.configs.check(Path(inventory[k]['entry']['identity']['workspace']), dict(os.environ), workspace=Path(inventory[k]['entry']['identity']['workspace'])) for k in selected},
            'receipts': receipts, 'activation_digest': activation_digest(), 'launcher_digest': launcher_digest()}
    if source_digest(scripts) != implementation or read_state(root / 'installation.json') != old:
        raise BoundaryError('cargo-repair-input-changed')
    plan = RepairPlan(home, scripts, encoded(data).decode())
    # Reserve the actual bounded write set, including replacement inode receipts.
    _check_capacity(plan)
    revalidate(plan)
    return plan


def revalidate(plan: RepairPlan, *, applying: bool = False) -> None:
    d = plan.data
    if d.get('home') != str(plan.home) or source_digest(plan.scripts_root) != d['implementation']:
        raise BoundaryError('cargo-repair-implementation-changed')
    core = d['core']
    if snapshot(plan.scripts_root).digest != core['runtime_digest']:
        raise BoundaryError('cargo-repair-runtime-changed')
    for name, expected in core['toolchains']['binaries']:
        if binary_digest(Path(name)) != expected:
            raise BoundaryError('cargo-repair-toolchain-changed')
    if binary_digest(Path(core['python']['path'])) != core['python']['sha256']:
        raise BoundaryError('cargo-repair-interpreter-changed')
    config = verify_configuration(plan.home, core)
    policy = policy_for(plan.home, core, Path(d['mount']))
    for key, expected in d['selected_toolchains'].items():
        source = Path(d['workspaces'][key]['entry']['identity']['workspace'])
        if list(policy.toolchains.check(None, source, dict(os.environ))) != expected:
            raise BoundaryError('cargo-repair-project-toolchain-changed')
    for key, expected in d['config_snapshots'].items():
        source = Path(d['workspaces'][key]['entry']['identity']['workspace'])
        if config.check(source, dict(os.environ), workspace=source) != expected:
            raise BoundaryError('cargo-repair-project-config-changed')
    for item in d['receipts']['toolchain-capabilities']['observations'].get('toolchains', []):
        if binary_digest(Path(item['rustc'])) != item['rustc_sha256']:
            raise BoundaryError('cargo-repair-compiler-changed')
    if (binary_digest(plan.home / '.cargo/bin/rustup') != core['toolchains']['launcher_sha256']
            or (plan.home / '.cargo/bin/cargo').resolve(strict=True) != (plan.home / '.cargo/bin/rustup').resolve(strict=True)):
        raise BoundaryError('cargo-repair-native-launcher-changed')
    qualified_quality_tools(core, d['receipts']['toolchain-capabilities']['observations'])
    old_core = d['before']['policy']['core']
    mount = Path(d['mount'])
    if migration_evidence(plan.home, old_core['volume'], core['volume'], mount) != d['transition']:
        raise BoundaryError('cargo-repair-migration-changed')
    for name, expected in d['inputs'].items():
        if applying and name.endswith('/' + entry.JOURNAL):
            continue  # Verified by its transaction step after the entry is disabled.
        if fingerprint(Path(name)) != expected:
            raise BoundaryError('cargo-repair-input-changed')
    if not applying:
        if read_state(plan.home / STATE_RELATIVE / 'installation.json') != d['before']:
            raise BoundaryError('cargo-repair-installation-changed')
        policy = verify_old(plan.home, d['before'], mount)
        if {k: inspect_workspace(policy, v['entry']) for k, v in d['workspaces'].items()} != d['workspaces']:
            raise BoundaryError('cargo-repair-workspace-changed')


def old_entry_processes(home: Path) -> list[int]:
    result = subprocess.run(['/bin/ps', '-axww', '-o', 'pid=,command='], capture_output=True, text=True, timeout=10)
    if result.returncode != 0:
        raise BoundaryError('cargo-repair-process-inventory-unavailable')
    runtime_prefix = str(home / STATE_RELATIVE / 'runtimes') + '/'
    return [int(line.strip().split(None, 1)[0]) for line in result.stdout.splitlines()
            if runtime_prefix in line and '/cargo-entry.py' in line]


def _save(plan: RepairPlan, journal: dict) -> None:
    raw = encoded(journal)
    if len(raw) > MAX_STATE_BYTES:
        raise BoundaryError('cargo-repair-journal-capacity-exceeded')
    path = plan.home / STATE_RELATIVE / JOURNAL
    _validate_journal(plan, journal)
    if os.path.lexists(path):
        current = read_state(path)
        if current.get('plan_id') == plan.plan_id:
            _validate_journal(plan, current)
            allowed = {'prepared': {'prepared', 'complete', 'rolling-back'},
                       'rolling-back': {'rolling-back', 'rolled-back'},
                       'complete': {'complete'}, 'rolled-back': {'rolled-back'}}
            count = len(current['writes'])
            if (current['generation'] != journal['generation']
                    or current['writes'] != journal['writes'][:count]
                    or len(journal['writes']) - count not in (0, 1)
                    or journal['stage'] not in allowed[current['stage']]):
                raise BoundaryError('cargo-repair-journal-changed')
        elif fingerprint(path) != plan.data['prior_journal']:
            raise BoundaryError('cargo-repair-journal-changed')
    elif plan.data['prior_journal'] != {'kind': 'absent'} or journal['writes']:
        raise BoundaryError('cargo-repair-journal-missing')
    atomic_file(path, raw, 0o600, file_state(path)[0])


def _move(source: Path, destination: Path) -> None:
    # All transaction moves stay in one already-opened destination directory.
    if source.parent != destination.parent:
        raise BoundaryError('cargo-repair-cross-directory-move')
    fd = open_directory(source.parent)
    try:
        os.rename(source.name, destination.name, src_dir_fd=fd, dst_dir_fd=fd)
        os.fsync(fd)
    finally:
        os.close(fd)


def _step(plan: RepairPlan, journal: dict, path: Path, value: dict, before: dict) -> None:
    """Persist intent before moving the original; retry only exact owned files."""
    key = str(path)
    raw = encoded(value)
    rows = journal['writes']
    row = next((r for r in rows if r['path'] == key), None)
    if row is None:
        if fingerprint(path) != before:
            raise BoundaryError('cargo-repair-file-changed')
        # A fresh unique name leaves any pre-journal crash remnants inert.
        nonce = uuid.uuid4().hex
        staged = path.parent / ('.cargo-repair-' + nonce + '-new')
        backup = path.parent / ('.cargo-repair-' + nonce + '-old')
        atomic_file(staged, raw, 0o600, {'kind': 'absent'})
        row = {'path': key, 'before': before, 'after': fingerprint(staged),
               'staged': str(staged), 'backup': str(backup), 'value': value}
        rows.append(row)
        _save(plan, journal)
    staged, backup = Path(row['staged']), Path(row['backup'])
    if (row['before'] != before or row['after'].get('sha256') != payload_digest(value)
            or staged.parent != path.parent or backup.parent != path.parent
            or not staged.name.startswith('.cargo-repair-') or not backup.name.startswith('.cargo-repair-')):
        raise BoundaryError('cargo-repair-journal-step-invalid')
    observed = fingerprint(path)
    if observed == row['before']:
        if fingerprint(backup) != {'kind': 'absent'} or fingerprint(staged) != row['after']:
            raise BoundaryError('cargo-repair-backup-drift')
        _move(path, backup)
        observed = {'kind': 'absent'}
    if observed == {'kind': 'absent'}:
        if fingerprint(backup) != row['before'] or fingerprint(staged) != row['after']:
            raise BoundaryError('cargo-repair-interrupted-step-drift')
        _move(staged, path)
    if fingerprint(path) != row['after'] or fingerprint(backup) != row['before']:
        raise BoundaryError('cargo-repair-file-changed')


def _installation(plan: RepairPlan, generation: str) -> dict:
    d = plan.data
    policy = {'core': d['core'], 'receipts': {k: payload_digest(v) for k, v in d['receipts'].items()}}
    retired = set(d['retired'])
    entries = {key: value for key, value in json.loads(json.dumps(d['before']['workspaces'])).items()
               if key not in retired}
    for key in d['selected']:
        entries[key]['identity']['volume_uuid'] = d['core']['volume']['volume_uuid']
    return dict(d['before'], policy=policy, workspaces=entries, generation=generation, status='active',
                activation_digest=d['activation_digest'], plan_id=activation_id(policy, d['activation_digest']))


def _delete_retired_output(mount: Path, volume_uuid: str, container_uuid: str, identity: dict) -> None:
    """Caller holds exclusive activity. Uses the live volume; recorded identity may be pre-migration.

    Output deletion for missing-source retire is intentional and not restored on rollback.
    """
    verify_volume(mount, volume_uuid, container_uuid)
    parent = mount / 'cargo' / 'targets' / identity['workspace_id']
    if not parent.exists():
        return
    if read_state(parent / 'workspace.json') != identity:
        raise BoundaryError('cargo-repair-output-identity-changed')
    parent_fd = open_directory(parent)
    mount_fd = -1
    try:
        private_directory(parent_fd)
        mount_fd = open_directory(mount)
        if os.fstat(parent_fd).st_dev != os.fstat(mount_fd).st_dev:
            raise BoundaryError('target-device-changed')
        device = os.fstat(parent_fd).st_dev
        try:
            target_fd = os.open('target', os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent_fd)
        except FileNotFoundError:
            target_fd = -1
        if target_fd >= 0:
            try:
                private_directory(target_fd)
                TargetStore._validate_tree(target_fd, device)
                TargetStore._empty(target_fd, device)
                if not same_inode(target_fd, parent_fd, 'target'):
                    raise BoundaryError('target-replaced')
                os.rmdir('target', dir_fd=parent_fd)
            finally:
                os.close(target_fd)
        for name in os.listdir(parent_fd):
            info = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
            if stat.S_ISDIR(info.st_mode):
                raise BoundaryError('unknown-target-entry-preserved')
            os.unlink(name, dir_fd=parent_fd)
        os.fsync(parent_fd)
    finally:
        if mount_fd >= 0:
            os.close(mount_fd)
        os.close(parent_fd)
    parent.rmdir()


def _drop_retired_registration(root: Path, key: str, plan_id: str) -> None:
    """Move owned registration metadata aside after the new generation commits."""
    suffix = '.cargo-repair-retire-' + plan_id[:16] + '-' + key[:16]
    for path in (root / 'workspaces' / key, root / 'workspace-provisions' / (key + '.json')):
        if not os.path.lexists(path):
            continue
        backup = path.parent / (path.name + suffix)
        if os.path.lexists(backup):
            raise BoundaryError('cargo-repair-retire-backup-exists')
        os.rename(path, backup)


def resume_repair_plan(home: Path, *, approval: str) -> RepairPlan:
    root = home.expanduser().resolve(strict=True) / STATE_RELATIVE
    journal = read_state(root / JOURNAL)
    if journal.get('plan_id') != approval or payload_digest(journal.get('plan', {})) != approval:
        raise BoundaryError('cargo-repair-approval-mismatch')
    plan = RepairPlan(home.resolve(strict=True), Path(__file__).parent.parent.resolve(), encoded(journal['plan']).decode())
    _validate_journal(plan, journal)
    return plan


def apply_repair_plan(plan: RepairPlan, *, approval: str) -> dict:
    if approval != plan.plan_id:
        raise BoundaryError('cargo-repair-approval-mismatch')
    d = plan.data
    root, mount = plan.home / STATE_RELATIVE, Path(d['mount'])
    with install_lock(root, allow_activation=True, require_existing=True):
        journal_path = root / JOURNAL
        prior = read_state(journal_path) if os.path.lexists(journal_path) else None
        if prior and prior.get('plan_id') == plan.plan_id:
            journal = prior
            _validate_journal(plan, journal)
            if journal['stage'] in {'rolling-back', 'rolled-back'}:
                raise BoundaryError('cargo-repair-rolled-back-generate-new-plan')
        else:
            revalidate(plan)
            if fingerprint(journal_path) != d['prior_journal'] or (prior and prior.get('stage') not in {'complete', 'rolled-back'}):
                raise BoundaryError('cargo-repair-another-transaction')
            journal = {'schema': 1, 'plan_id': plan.plan_id, 'plan': d, 'stage': 'prepared',
                       'generation': str(uuid.uuid4()), 'writes': []}
            _save(plan, journal)
        revalidate(plan, applying=True)
        expected = _installation(plan, journal['generation'])
        current = read_state(root / 'installation.json')
        if journal['stage'] == 'complete' or current == expected:
            if current != expected:
                raise BoundaryError('cargo-repair-final-state-changed')
            policy, _ = load_installation(plan.home)
            for key in d['selected']:
                verify_workspace(policy, expected['workspaces'][key]['identity'])
            journal['stage'] = 'complete'
            _save(plan, journal)
            for key in d['retired']:
                _drop_retired_registration(root, key, plan.plan_id)
            return {'status': 'repaired', 'plan_id': plan.plan_id, 'workspaces': workspace_health(policy, expected['workspaces'])}
        inactive = dict(d['before'], status='repairing')
        if current == d['before']:
            atomic_file(root / 'installation.json', encoded(inactive), 0o600, file_state(root / 'installation.json')[0])
        elif current != inactive:
            raise BoundaryError('cargo-repair-installation-changed')
        # Closing admission precedes this inventory. New old-entry invocations now
        # fail loading; already-loaded calls must exit before any ownership moves.
        if old_entry_processes(plan.home):
            raise BoundaryError('cargo-repair-old-entry-still-running')
        with _locked_workspaces(plan, journal):
            revalidate(plan, applying=True)
            stage_runtime_locked(plan.home, plan.scripts_root, expected_digest=d['core']['runtime_digest'])
            for key in d['selected']:
                item = d['workspaces'][key]
                identity = dict(item['entry']['identity'], volume_uuid=d['core']['volume']['volume_uuid'])
                for path in (root / 'workspaces' / key / 'workspace.json', mount / 'cargo/targets' / key / 'workspace.json'):
                    _step(plan, journal, path, identity, item['files'][str(path)])
                path = root / 'workspace-provisions' / (key + '.json')
                saved = dict(item['journal']['plan'], identity=identity)
                new_journal = dict(item['journal'], plan=saved, plan_id=payload_digest(saved),
                                   layout=workspace_layout(root, mount, d['core']['volume']['container_uuid'], identity))
                _step(plan, journal, path, new_journal, item['files'][str(path)])
            launcher_payload = {'core': d['core'], 'implementation_digest': d['launcher_digest']}
            launcher_id = payload_digest(launcher_payload)
            launcher_path = entry.target(plan.home, launcher_id)
            ensure_directory(launcher_path.parent)
            raw = entry.script(plan.home, d['core'])
            observed, existing = file_state(launcher_path)
            if observed['kind'] == 'absent':
                atomic_file(launcher_path, raw, 0o700, observed)
            elif existing != raw or observed['mode'] != 0o700:
                raise BoundaryError('cargo-repair-launcher-artifact-drift')
            entry.verify_script(plan.home, d['core'], launcher_id)
            ensure_directory(root / 'qualification')
            for receipt in d['receipts'].values():
                path = root / 'qualification' / (payload_digest(receipt) + '.json')
                observed, raw = file_state(path)
                if observed['kind'] == 'absent':
                    atomic_file(path, encoded(receipt), 0o600, observed)
                elif raw != encoded(receipt):
                    raise BoundaryError('cargo-repair-receipt-drift')
            _step(plan, journal, root / entry.JOURNAL,
                  {'schema': 1, 'plan': launcher_payload, 'plan_id': launcher_id, 'stage': 'linked'},
                  d['inputs'][str(root / entry.JOURNAL)])
            link = plan.home / '.local/bin/cargo'
            old_target = entry.target(plan.home, d['launcher_before']['plan_id'])
            _switch_link(link, old_target, launcher_path)
            policy = policy_for(plan.home, d['core'], mount)
            for key in d['selected']:
                identity = expected['workspaces'][key]['identity']
                verify_workspace_layout(policy, identity)
                with TargetStore(mount, policy.container_uuid, identity)._open():
                    pass
            for key in d['retired']:
                _delete_retired_output(mount, d['core']['volume']['volume_uuid'],
                                       d['core']['volume']['container_uuid'],
                                       d['workspaces'][key]['entry']['identity'])
            revalidate(plan, applying=True)
            if read_state(root / 'installation.json') != inactive:
                raise BoundaryError('cargo-repair-installation-changed')
            atomic_file(root / 'installation.json', encoded(expected), 0o600, file_state(root / 'installation.json')[0])
            load_installation(plan.home)
            journal['stage'] = 'complete'
            _save(plan, journal)
        for key in d['retired']:
            _drop_retired_registration(root, key, plan.plan_id)
        return {'status': 'repaired', 'plan_id': plan.plan_id,
                'workspaces': workspace_health(policy, expected['workspaces'])}


def _switch_link(link: Path, before: Path, after: Path) -> None:
    if not link.is_symlink() or os.readlink(link) not in (str(before), str(after)):
        raise BoundaryError('cargo-repair-launcher-link-drift')
    if os.readlink(link) == str(after):
        return
    parent = open_directory(link.parent)
    temporary = '.cargo-repair-link-' + uuid.uuid4().hex
    try:
        os.symlink(str(after), temporary, dir_fd=parent)
        if os.readlink(link.name, dir_fd=parent) != str(before):
            raise BoundaryError('cargo-repair-launcher-link-drift')
        os.replace(temporary, link.name, src_dir_fd=parent, dst_dir_fd=parent)
        os.fsync(parent)
    finally:
        try:
            os.unlink(temporary, dir_fd=parent)
        except FileNotFoundError:
            pass
        os.close(parent)


def _write_specs(plan: RepairPlan, rows: list[dict]) -> list[tuple[Path, dict, dict]]:
    """Derive the only permitted write set from the approved plan, not journal paths."""
    d = plan.data
    root, mount = plan.home / STATE_RELATIVE, Path(d['mount'])
    after = {r['path']: r['after'] for r in rows}
    specs = []
    for key in d['selected']:
        item = d['workspaces'][key]
        identity = dict(item['entry']['identity'], volume_uuid=d['core']['volume']['volume_uuid'])
        layout = dict(item['layout'])
        for name, path in (('state-owner', root / 'workspaces' / key / 'workspace.json'),
                           ('output-owner', mount / 'cargo/targets' / key / 'workspace.json')):
            before = item['files'][str(path)]
            specs.append((path, identity, before))
            state = after.get(str(path), before)
            layout[name] = [state['device'], state['inode']]
        saved = dict(item['journal']['plan'], identity=identity)
        value = dict(item['journal'], plan=saved, plan_id=payload_digest(saved), layout=layout)
        path = root / 'workspace-provisions' / (key + '.json')
        specs.append((path, value, item['files'][str(path)]))
    launcher = {'core': d['core'], 'implementation_digest': d['launcher_digest']}
    path = root / entry.JOURNAL
    specs.append((path, {'schema': 1, 'plan': launcher, 'plan_id': payload_digest(launcher), 'stage': 'linked'},
                  d['inputs'][str(path)]))
    return specs


def _validate_journal(plan: RepairPlan, journal: dict) -> None:
    if (set(journal) != {'schema', 'plan_id', 'plan', 'stage', 'generation', 'writes'}
            or journal['schema'] != 1 or journal['plan_id'] != plan.plan_id or journal['plan'] != plan.data
            or journal['stage'] not in {'prepared', 'complete', 'rolling-back', 'rolled-back'}
            or not isinstance(journal['writes'], list)):
        raise BoundaryError('cargo-repair-journal-invalid')
    canonical_uuid(journal['generation'])
    rows = journal['writes']
    if any(not isinstance(r, dict) or set(r) != {'path', 'before', 'after', 'staged', 'backup', 'value'}
           for r in rows):
        raise BoundaryError('cargo-repair-journal-invalid')
    specs = _write_specs(plan, rows)
    if len(rows) > len(specs) or (journal['stage'] == 'complete' and len(rows) != len(specs)):
        raise BoundaryError('cargo-repair-journal-invalid')
    for row, (path, value, before) in zip(rows, specs):
        staged, backup = Path(row['staged']), Path(row['backup'])
        after = row['after']
        if (row['path'] != str(path) or row['before'] != before or row['value'] != value
                or not isinstance(after, dict) or set(after) != set(before)
                or after.get('kind') != 'file' or after.get('sha256') != payload_digest(value)
                or after.get('mode') != 0o600 or after.get('parent') != before['parent']
                or after.get('device') != before['device'] or type(after.get('inode')) is not int
                or staged.parent != path.parent or backup.parent != path.parent
                or not re.fullmatch(r'\.cargo-repair-[a-f0-9]{32}-new', staged.name)
                or backup.name != staged.name[:-3] + 'old'):
            raise BoundaryError('cargo-repair-journal-step-invalid')


def _check_row(row: dict) -> None:
    current, staged, backup = (fingerprint(Path(row[k])) for k in ('path', 'staged', 'backup'))
    before, after, absent = row['before'], row['after'], {'kind': 'absent'}
    if (current, staged, backup) not in ((before, after, absent), (absent, after, before),
                                        (after, absent, before)):
        raise BoundaryError('cargo-repair-file-changed')


@contextmanager
def _locked_workspaces(plan: RepairPlan, journal: dict):
    """Hold original locks even in a rename gap; never initialize replacement state."""
    _validate_journal(plan, journal)
    d = plan.data
    root, mount = plan.home / STATE_RELATIVE, Path(d['mount'])
    with ExitStack() as stack:
        for key, item in sorted(d['workspaces'].items()):
            path = root / 'workspaces' / key
            for name, directory in (('state', path), ('tasks', path / 'tasks')):
                if list(directory_identity(directory, private=True)) != item['layout'][name]:
                    raise BoundaryError('cargo-repair-stable-state-replaced')
            parent = open_directory(path)
            stack.callback(os.close, parent)
            for name in ('activity.lock', 'journal.lock'):
                fd = os.open(name, os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
                stack.callback(os.close, fd)
                private_file(fd)
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    raise BoundaryError('cargo-repair-workspace-busy') from None
                if not same_inode(fd, parent, name) or fingerprint(path / name) != item['files'][str(path / name)]:
                    raise BoundaryError('cargo-repair-stable-state-replaced')
            tasks = open_directory(path / 'tasks')
            stack.callback(os.close, tasks)
            private_directory(tasks)
            if os.listdir(tasks):
                raise BoundaryError('cargo-repair-unfinished-task')
        # No old task can mutate these anchors after admission closes and locks are held.
        changed = {r['path']: r for r in journal['writes']}
        for key, item in d['workspaces'].items():
            for path, before in item['files'].items():
                if path in changed:
                    _check_row(changed[path])
                elif fingerprint(Path(path)) != before:
                    raise BoundaryError('cargo-repair-workspace-changed')
            output = mount / 'cargo/targets' / key
            if 'output' in item['layout']:
                if list(directory_identity(output, private=True)) != item['layout']['output']:
                    raise BoundaryError('cargo-repair-output-replaced')
            elif os.path.lexists(output):
                raise BoundaryError('cargo-repair-output-appeared')
            source = Path(item['entry']['identity']['workspace'])
            if 'source_inode' in item:
                if list(directory_identity(source)) != item['source_inode']:
                    raise BoundaryError('cargo-repair-source-replaced')
                check_compatibility_target(source, output / 'target')
                link = source / 'target'
                if (os.readlink(link) if link.is_symlink() else None) != item['compatibility_link']:
                    raise BoundaryError('cargo-repair-compatibility-link-changed')
            elif os.path.lexists(source):
                raise BoundaryError('cargo-repair-source-appeared')
        for row in journal['writes']:
            _check_row(row)
        yield


def rollback_repair_plan(plan: RepairPlan, *, approval: str) -> dict:
    """Restore only an uncommitted transaction. Completed repair is a new baseline."""
    if approval != plan.plan_id:
        raise BoundaryError('cargo-repair-approval-mismatch')
    root = plan.home / STATE_RELATIVE
    with install_lock(root, allow_activation=True, require_existing=True):
        journal = read_state(root / JOURNAL)
        _validate_journal(plan, journal)
        before = plan.data['before']
        inactive = dict(before, status='repairing')
        current = read_state(root / 'installation.json')
        if journal['stage'] == 'rolled-back':
            if current != before:
                raise BoundaryError('cargo-repair-installation-changed')
            return {'status': 'rolled-back', 'plan_id': plan.plan_id}
        if current == _installation(plan, journal['generation']) or journal['stage'] == 'complete':
            raise BoundaryError('cargo-repair-already-committed')
        if current not in (before, inactive):
            raise BoundaryError('cargo-repair-installation-changed')
        if current == before and journal['stage'] != 'rolling-back':
            atomic_file(root / 'installation.json', encoded(inactive), 0o600, file_state(root / 'installation.json')[0])
        if old_entry_processes(plan.home):
            raise BoundaryError('cargo-repair-old-entry-still-running')
        with _locked_workspaces(plan, journal):
            journal['stage'] = 'rolling-back'
            _save(plan, journal)
            d = plan.data
            new_target = entry.target(plan.home, payload_digest({'core': d['core'], 'implementation_digest': d['launcher_digest']}))
            old_target = entry.target(plan.home, d['launcher_before']['plan_id'])
            _switch_link(plan.home / '.local/bin/cargo', new_target, old_target)
            for row in reversed(journal['writes']):
                _check_row(row)
                path, staged, backup = (Path(row[k]) for k in ('path', 'staged', 'backup'))
                if fingerprint(path) == row['after']:
                    _move(path, staged)
                if fingerprint(path) == {'kind': 'absent'}:
                    _move(backup, path)
                if fingerprint(path) != row['before']:
                    raise BoundaryError('cargo-repair-rollback-drift')
            if read_state(root / 'installation.json') not in (before, inactive):
                raise BoundaryError('cargo-repair-installation-changed')
            if read_state(root / 'installation.json') != before:
                atomic_file(root / 'installation.json', encoded(before), 0o600, file_state(root / 'installation.json')[0])
            journal['stage'] = 'rolled-back'
            _save(plan, journal)
        return {'status': 'rolled-back', 'plan_id': plan.plan_id}


def _check_capacity(plan: RepairPlan) -> None:
    rows = []
    for index in range(3 * len(plan.data['selected']) + 1):
        path, value, before = _write_specs(plan, rows)[index]
        rows.append({'path': str(path), 'before': before,
                     'after': dict(before, sha256=payload_digest(value), mode=0o600, inode=2**64 - 1),
                     'staged': str(path.parent / ('.cargo-repair-' + '0' * 32 + '-new')),
                     'backup': str(path.parent / ('.cargo-repair-' + '0' * 32 + '-old')), 'value': value})
    largest = {'schema': 1, 'plan_id': plan.plan_id, 'plan': plan.data,
               'stage': 'rolling-back', 'generation': '0' * 36, 'writes': rows}
    if len(encoded(largest)) > MAX_STATE_BYTES:
        raise BoundaryError('cargo-repair-plan-capacity-exceeded')
