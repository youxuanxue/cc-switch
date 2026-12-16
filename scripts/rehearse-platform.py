#!/usr/bin/env python3
"""Offline migration acceptance, never a runtime installer. All writes go to a new lab."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


# Frozen authoring inputs, not a second editable catalog. Read Git objects, never working copies.
SKILLS = '388f19825be19637958855aff0c9d0d0699131c5'
SKILLS_NEXT = 'becb8c7e3be7765c87b66a07a2881e3557a0b3a8'
RULES = '2a653460a02c23a3be652c9418db1cd5a3bb0e50'
REVIEW_PACKAGE = '00c0bd0add8d8e5c41bb72e6a00fb3496ca344319c3d028ebe957bf23d7873e8'


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(argv, workdir, env, expected=0, reason=None):
    result = subprocess.run(argv, cwd=workdir, env=env, capture_output=True, timeout=60)
    require(result.returncode == expected,
            f'{Path(argv[0]).name} exit {result.returncode}, expected {expected}')
    if reason:
        require(reason.encode() in result.stderr, 'unexpected rejection reason')
    return result.stdout


def stage(repo, revision, paths, dest, lab, env):
    def git(*args):
        return run(['git', '--no-replace-objects', '-C', repo, *args], lab, env)

    tree = git('ls-tree', '-rz', revision, '--', *paths)
    found = set()
    for row in tree.split(b'\0'):
        if not row:
            continue
        metadata, name = row.decode().split('\t', 1)
        mode, kind, oid = metadata.split()
        require(mode in ('100644', '100755') and kind == 'blob', 'unexpected source object')
        rel = Path(name)
        require(not rel.is_absolute() and '..' not in rel.parts, 'invalid package path')
        target = dest / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        with target.open('xb') as out:
            out.write(git('cat-file', 'blob', oid))
        target.chmod(int(mode[-3:], 8))
        found.update([name, *(str(p) for p in rel.parents)])
    require(set(paths) <= found, 'incomplete pinned snapshot')


def digest(root):
    h = hashlib.sha256()
    for path in sorted(root.rglob('*')):
        require(not path.is_symlink(), 'unexpected package link')
        if path.is_file():
            h.update(json.dumps([str(path.relative_to(root)), path.stat().st_mode & 0o111,
                                 hashlib.sha256(path.read_bytes()).hexdigest()]).encode())
    return h.hexdigest()


def verify_governance(package, expected, lab, env):
    require(digest(package) == expected, 'governance digest mismatch')
    review = package / 'scripts/review'
    def check(tool, *args, code=0):
        return json.loads(run([sys.executable, '-I', '-B', review / tool, *args, '--json'],
                              lab, env, code))
    high = check('pipeline.py', 'dimensions', '--risk', 'high', '--mode', 'full_conformance')
    require('conformance' in high['dimensions'], 'missing high-risk review checks')
    for risk, code in [('normal', 0), ('high', 1)]:
        args = ['--key', 'lab', '--state-file', lab / 'loop.json']
        check('loop_state.py', 'init', *args, '--risk', risk)
        result = check('loop_state.py', 'gate', *args, code=code)
        require(result['verdict'] == ('halt' if code else 'continue'), 'push gate changed')


def rehearse(args, lab):
    env = {'HOME': str(lab), 'PATH': '/usr/bin:/bin', 'TMPDIR': str(lab),
           'GIT_CONFIG_NOSYSTEM': '1', 'GIT_TERMINAL_PROMPT': '0', 'GIT_ALLOW_PROTOCOL': ''}
    catalog = lab / 'catalog'
    next_catalog = lab / 'next-catalog'
    package_paths = ['skills.yaml', 'xj-review', 'git-worktree-submodule',
                     'spec-pack', 'upstream-merge']
    stage(args.skills, SKILLS, package_paths, catalog, lab, env)
    stage(args.skills, SKILLS_NEXT, package_paths, next_catalog, lab, env)
    # Run the preview on the original v1 bytes before constructing the legacy CLI fixture.
    yaml = catalog / 'skills.yaml'
    probe = lab / 'empty-home'
    probe.mkdir()
    empty_env = dict(env, HOME=str(probe), CC_SWITCH_TEST_HOME=str(probe), PATH=str(probe))
    report = json.loads(run([args.cli, 'skills', 'doctor', '--platform', '--json',
                             '--catalog', yaml], probe, empty_env))
    require(not list(probe.iterdir()) and report['status'] == 'ok'
            and report['scope'] == 'platform_catalog' and not report['execution_enabled']
            and report['catalog_schema'] == 1 and not report['git_packages_verified']
            and report['skills'] - report['git_pins'] == 4 and report['recommended'] == 2,
            'preview changed state or misclassified the frozen v1 catalog')
    # Set release identity explicitly: the staging directory is not an authoring checkout.
    def legacy_fixture(snapshot, revision):
        source = snapshot / 'skills.yaml'
        original = source.read_bytes()
        require(original.startswith(b'schema: 1\n'), 'unexpected source schema')
        source.write_bytes(f'revision: "{revision}"\n'.encode() + original.split(b'\n', 1)[1])
        return source

    yaml = legacy_fixture(catalog, SKILLS)
    next_yaml = legacy_fixture(next_catalog, SKILLS_NEXT)
    require(digest(catalog / 'xj-review') != digest(next_catalog / 'xj-review'),
            'pinned upgrade has no package drift')
    package = lab / 'project/dev-rules'
    stage(args.rules, RULES, ['scripts/review', 'rules', 'schemas/review.schema.json',
                             'global/CLAUDE.md'], package, lab, env)
    pin = REVIEW_PACKAGE
    verify_governance(package, pin, lab, env)
    sentinel = lab / 'drifted-review-executed'
    pipeline = package / 'scripts/review/pipeline.py'
    original_pipeline = pipeline.read_bytes()
    future_import = b'from __future__ import annotations\n'
    require(original_pipeline.count(future_import) == 1, 'unexpected review script prelude')
    injection = ('from pathlib import Path as _DriftSentinelPath\n'
                 f'_DriftSentinelPath({str(sentinel)!r}).touch()\n').encode()
    pipeline.write_bytes(original_pipeline.replace(future_import, future_import + injection, 1))
    try:
        verify_governance(package, pin, lab, env)
    except RuntimeError as error:
        if str(error) != 'governance digest mismatch':
            raise
    else:
        raise RuntimeError('project accepted a changed governance package')
    require(not sentinel.exists(), 'drifted review code executed before digest verification')

    def core(home, *argv, code=0, reason=None):
        local = dict(env, HOME=str(home), CC_SWITCH_TEST_HOME=str(home),
                     CC_SWITCH_CATALOG=str(yaml), XDG_CONFIG_HOME=str(home / '.config'))
        return run([args.cli, 'skills', *argv], home, local, code, reason)

    snapshots = {SKILLS: catalog, SKILLS_NEXT: next_catalog}

    def inspect(home, agent, revision=SKILLS):
        report = json.loads(core(home, 'doctor', '--json'))
        require(report['in_use_agents'] == [agent] and not report['broken'] and
                not report['duplicate'] and len(report['projections']) == 1 and
                report['projections'][0]['aligned'], 'device projections drifted')
        require(report['catalog_ref']['revision'] == revision, 'unexpected catalog revision')
        names = sorted(s['name'] for s in report['library'] if s['provenance'] == 'catalog-managed')
        require(len(names) == len(report['library']), 'draft was included')
        for name in names:
            target = home / f'.{agent}/skills' / name
            require(target.is_symlink() and target.resolve() == home / '.cc-switch/skills' / name,
                    'projection points outside the local library')
            require(digest(target.resolve()) == digest(snapshots[revision] / name),
                    'content or mode drift')
        return names

    a, b = lab / 'device-a', lab / 'different path/device-b'
    a.mkdir()
    b.mkdir(parents=True)
    core(a, 'open', '--agent', 'cursor', '--skill', 'xj-review')
    core(a, 'install', 'spec-pack')
    members = inspect(a, 'cursor')
    require(members == ['spec-pack', 'xj-review'], 'unexpected implicit install')
    # Simulate the portable intent only, never copy the source DB, marker, or device grants.
    core(b, 'open', '--agent', 'codex')
    require(not inspect(b, 'codex'), 'new machine activated without selection')
    core(b, 'install', *members)
    core(b, 'sync')
    core(b, 'sync')
    require(inspect(b, 'codex') == members and not os.path.lexists(b / '.cursor/skills'),
            'restore copied source agent selection or changed membership')
    # Core checks dirty bytes when an upgrade is pending, not on a no-op sync.
    edit = b / '.cc-switch/skills/xj-review/SKILL.md'
    edit.write_bytes(b'local edit')
    require(digest(edit.parent) != digest(catalog / 'xj-review'), 'undetected local drift')
    # Positive control: the same real pinned update must succeed on the clean device.
    yaml = next_yaml
    core(a, 'sync')
    require(inspect(a, 'cursor', SKILLS_NEXT) == members, 'clean device failed to upgrade')
    core(b, 'sync', code=1, reason='catalog-managed 副本被改脏，拒绝覆盖: xj-review')
    after = json.loads(core(b, 'doctor', '--json'))
    require(edit.read_bytes() == b'local edit' and after['catalog_ref']['revision'] == SKILLS,
            'dirty managed content or revision was replaced')
    return {'scope': 'isolated-rehearsal', 'catalog': report, 'skills': members,
            'clean_upgrade': 'verified', 'governance_sha256': pin,
            'high_risk_gate': 'halt', 'governance_drift': 'rejected',
            'dirty_sync': 'rejected', 'production_cutover': False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--skills', type=Path, required=True, help='local agent-skills Git repository')
    parser.add_argument('--rules', type=Path, required=True, help='local dev-rules Git repository')
    parser.add_argument('--cli', type=Path, default=Path('src-tauri/target/debug/cc-switch'))
    args = parser.parse_args()
    for key in vars(args):
        setattr(args, key, getattr(args, key).resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix='platform-rehearsal-') as temp:
        print(json.dumps(rehearse(args, Path(temp).resolve()), indent=2))


if __name__ == '__main__':
    main()
