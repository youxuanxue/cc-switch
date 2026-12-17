"""Initial Cargo configuration transaction, before runtime activation only.

This internal stage is not a complete installation and has no public apply CLI.
The final installer must bind entry qualification, volume and migration evidence
before invoking it. Backups can contain configuration secrets: never serialize
their contents into plans, journals, errors or stdout.
"""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
import fcntl
import hashlib
import json
import os
from pathlib import Path
import stat
import uuid

from .configuration import ConfigPolicy, MAX_CONFIG_BYTES, OUTPUT_KEYS, parse_config, review_keys
from .state import BoundaryError, STATE_RELATIVE, open_directory, private_directory, private_file, read_json, same_inode


SENTINEL = b"host-clean Cargo Bound: output disabled outside managed tasks\n"
TRANSACTION = "config-install"


def digest(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def encoded(value: dict) -> bytes:
    return (json.dumps(value, sort_keys=True, ensure_ascii=True) + "\n").encode()


def file_state(path: Path) -> tuple[dict, bytes | None]:
    parent = descriptor = -1
    try:
        parent = open_directory(path.parent)
        descriptor = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        info = os.fstat(descriptor)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_nlink != 1 or info.st_size > MAX_CONFIG_BYTES or info.st_mode & 0o022):
            raise BoundaryError("config-install-unsafe-file")
        with os.fdopen(descriptor, "rb", closefd=False) as stream:
            raw = stream.read(MAX_CONFIG_BYTES + 1)
        if len(raw) > MAX_CONFIG_BYTES:
            raise BoundaryError("config-install-oversized-file")
        return {"kind": "file", "sha256": digest(raw), "mode": stat.S_IMODE(info.st_mode)}, raw
    except FileNotFoundError:
        return {"kind": "absent"}, None
    except OSError as exc:
        raise BoundaryError("config-install-unreadable-file") from exc
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        if parent >= 0:
            os.close(parent)


def desired_state(raw: bytes, mode: int = 0o600) -> dict:
    return {"kind": "file", "sha256": digest(raw), "mode": mode}


def stage_implementation_digest() -> str:
    files = {}
    for name in ("install.py", "configuration.py", "state.py", "entry.py", "artifact.py"):
        observed, raw = file_state(Path(__file__).parent / name)
        if raw is None:
            raise BoundaryError("config-install-source-unavailable")
        files[name] = observed["sha256"]
    return digest(encoded(files))


def merge_include(original: bytes, include: Path) -> bytes:
    parsed = parse_config(original)
    if "include" in parsed or any(key != "target" for key in review_keys(parsed)):
        raise BoundaryError("config-install-existing-override")
    target = parsed.get("target", {})
    if not isinstance(target, dict) or any(not isinstance(item, dict) or set(item) - {"linker", "ar"}
                                           for item in target.values()):
        raise BoundaryError("config-install-existing-command")
    # Insert only after parsing the whole source, then prove semantic preservation.
    prefix = ('include = [' + json.dumps(str(include), ensure_ascii=False) + ']\n').encode("utf-8")
    merged = prefix + original
    if parse_config(merged) != dict(parsed, include=[str(include)]):
        raise BoundaryError("config-install-merge-invalid")
    return merged


@dataclass(frozen=True)
class ConfigPlan:
    home: Path
    config: Path
    before: dict
    desired: dict
    shadow: Path
    implementation_digest: str

    def validate(self) -> None:
        if self.implementation_digest != stage_implementation_digest():
            raise BoundaryError("config-install-implementation-changed")
        paths = {self.home / ".cargo/config", self.home / ".cargo/config.toml"}
        if (not self.home.is_absolute() or self.home.resolve(strict=True) != self.home
                or {self.config, self.shadow} != paths):
            raise BoundaryError("config-install-plan-invalid")
        for value, allow_absent in ((self.before, True), (self.desired, False)):
            if allow_absent and value == {"kind": "absent"}:
                continue
            if (not isinstance(value, dict) or set(value) != {"kind", "sha256", "mode"}
                    or value["kind"] != "file" or not isinstance(value["sha256"], str)
                    or len(value["sha256"]) != 64 or any(char not in "0123456789abcdef" for char in value["sha256"])
                    or type(value["mode"]) is not int or value["mode"] < 0
                    or value["mode"] & ~0o755 or value["mode"] & 0o022):
                raise BoundaryError("config-install-plan-invalid")

    @property
    def root(self) -> Path:
        return self.home / STATE_RELATIVE

    def payload(self) -> dict:
        return {"schema": 1, "stage_kind": "initial-config-only", "home": str(self.home),
                "config": str(self.config), "shadow": str(self.shadow),
                "state_root": str(self.root), "before": self.before, "desired": self.desired,
                "implementation_digest": self.implementation_digest,
                "sentinel_sha256": digest(SENTINEL), "defaults_sha256": digest(_defaults(self))}

    @property
    def plan_id(self) -> str:
        return digest(encoded(self.payload()))


def _no_activation(root: Path) -> None:
    if os.path.lexists(root / "installation.json"):
        raise BoundaryError("configuration-stage-after-activation-refused")


def build_config_plan(home: Path) -> ConfigPlan:
    home = home.expanduser().resolve(strict=True)
    root = home / STATE_RELATIVE
    _no_activation(root)
    paths = [home / ".cargo" / name for name in ("config", "config.toml")]
    observed = [file_state(path) for path in paths]
    existing = [index for index, (value, _) in enumerate(observed) if value["kind"] != "absent"]
    if len(existing) > 1:
        raise BoundaryError("ambiguous-global-cargo-config")
    index = existing[0] if existing else 1
    before, raw = observed[index]
    journal_path = root / TRANSACTION / "journal.json"
    is_rolled_back = False
    if journal_path.exists():
        try:
            from .state import read_json
            d = open_directory(root / TRANSACTION)
            try:
                j = read_json(d, "journal.json")
                is_rolled_back = (j.get("stage") == "rolled-back")
            finally:
                os.close(d)
        except Exception:
            is_rolled_back = False

    if not is_rolled_back:
        for name in ("blocked", "cargo-default.toml", TRANSACTION):
            if os.path.lexists(root / name):
                raise BoundaryError("configuration-stage-already-present-use-resume")
    merged = merge_include(raw or b"", root / "cargo-default.toml")
    plan = ConfigPlan(home, paths[index], before, desired_state(merged, before.get("mode", 0o600)),
                      paths[1 - index], stage_implementation_digest())
    plan.validate()
    return plan


def ensure_directory(path: Path, *, private: bool = True) -> None:
    """Create missing components without adopting symlink ancestors or chmod."""
    descriptor = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
    try:
        if not path.is_absolute() or ".." in path.parts:
            raise BoundaryError("config-install-noncanonical-path")
        for name in path.parts[1:]:
            try:
                os.mkdir(name, 0o700, dir_fd=descriptor)
                os.fsync(descriptor)
            except FileExistsError:
                pass
            child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
            os.close(descriptor)
            descriptor = child
        info = os.fstat(descriptor)
        if private:
            private_directory(descriptor)
        elif info.st_uid != os.getuid() or info.st_mode & 0o022:
            raise BoundaryError("config-install-unsafe-directory")
    finally:
        os.close(descriptor)


def atomic_file(path: Path, raw: bytes, mode: int, expected: dict) -> None:
    parent = open_directory(path.parent)
    temporary = ".cargo-install-" + str(uuid.uuid4())
    descriptor = -1
    try:
        descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                             0o600, dir_fd=parent)
        with os.fdopen(descriptor, "wb", closefd=False) as stream:
            stream.write(raw)
            stream.flush()
            os.fchmod(descriptor, mode)
            os.fsync(descriptor)
        if file_state(path)[0] != expected:
            raise BoundaryError("config-install-file-drift")
        current_parent = open_directory(path.parent)
        try:
            held, current = os.fstat(parent), os.fstat(current_parent)
            if (held.st_dev, held.st_ino) != (current.st_dev, current.st_ino):
                raise BoundaryError("config-install-parent-drift")
        finally:
            os.close(current_parent)
        os.replace(temporary, path.name, src_dir_fd=parent, dst_dir_fd=parent)
        os.fsync(parent)
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        try:
            os.unlink(temporary, dir_fd=parent)
        except FileNotFoundError:
            pass
        os.close(parent)


@contextmanager
def install_lock(root: Path, *, allow_activation: bool = False, require_existing: bool = False):
    if not require_existing:
        ensure_directory(root)
    parent = open_directory(root)
    descriptor = -1
    try:
        if ((require_existing or any(os.path.lexists(root / name) for name in (
                TRANSACTION, "runtimes", "installation.json", "launcher-install.json", "launchers",
                "workspaces", "workspace-provisions")))
                and not os.path.lexists(root / "config-install.lock")):
            raise BoundaryError("config-install-lock-missing")
        descriptor = os.open("config-install.lock", os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
                             | (0 if require_existing else os.O_CREAT),
                             0o600, dir_fd=parent)
        private_file(descriptor)
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if not same_inode(descriptor, parent, "config-install.lock"):
            raise BoundaryError("config-install-lock-replaced")
        if not allow_activation:
            _no_activation(root)
        yield
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        os.close(parent)


def _defaults(plan: ConfigPlan) -> bytes:
    path = json.dumps(str(plan.root / "blocked" / "target"), ensure_ascii=False)
    return ("[build]\n" + "".join(key + " = " + path + "\n" for key in sorted(OUTPUT_KEYS))).encode()


def _journal(plan: ConfigPlan, stage: str) -> dict:
    return {"schema": 1, "plan_id": plan.plan_id, "plan": plan.payload(), "stage": stage}


def _write_journal(plan: ConfigPlan, stage: str) -> None:
    path = plan.root / TRANSACTION / "journal.json"
    atomic_file(path, encoded(_journal(plan, stage)), 0o600, file_state(path)[0])


def _load(plan: ConfigPlan) -> dict:
    directory = open_directory(plan.root / TRANSACTION)
    try:
        private_directory(directory)
        value = read_json(directory, "journal.json")
    finally:
        os.close(directory)
    if (value.get("stage") not in {"prepared", "configured", "rolling-back", "rolled-back"}
            or value != _journal(plan, value.get("stage"))):
        raise BoundaryError("config-install-journal-mismatch")
    return value


def resume_config_plan(home: Path, *, approval: str) -> ConfigPlan:
    """Recover the original plan after process restart; never infer it from current files."""
    home = home.expanduser().resolve(strict=True)
    root = home / STATE_RELATIVE
    _no_activation(root)
    directory = open_directory(root / TRANSACTION)
    try:
        private_directory(directory)
        value = read_json(directory, "journal.json")
    finally:
        os.close(directory)
    try:
        saved = value["plan"]
        plan = ConfigPlan(home, Path(saved["config"]), saved["before"], saved["desired"],
                          Path(saved["shadow"]), saved["implementation_digest"])
        plan.validate()
        if value != _journal(plan, value.get("stage")):
            raise BoundaryError("config-install-journal-mismatch")
    except (KeyError, TypeError, ValueError) as exc:
        raise BoundaryError("config-install-journal-invalid") from exc
    if approval != plan.plan_id:
        raise BoundaryError("config-install-approval-mismatch")
    _load(plan)
    _verify_backup(plan)
    return plan


def _verify_backup(plan: ConfigPlan) -> tuple[bytes, bytes]:
    before = (plan.root / TRANSACTION / "before.bin")
    after = (plan.root / TRANSACTION / "after.bin")
    prior, original = file_state(before)
    desired, replacement = file_state(after)
    if (prior != desired_state(original or b"") or desired != desired_state(replacement or b"")
            or original is None or replacement is None
            or (plan.before["kind"] == "file" and digest(original) != plan.before["sha256"])
            or (plan.before["kind"] == "absent" and original != b"")
            or desired["sha256"] != plan.desired["sha256"]
            or merge_include(original, plan.root / "cargo-default.toml") != replacement):
        raise BoundaryError("config-install-backup-mismatch")
    return original, replacement


def _check_targets(plan: ConfigPlan, *, configured: bool = False) -> None:
    plan.validate()
    _no_activation(plan.root)
    if file_state(plan.shadow)[0] != {"kind": "absent"}:
        raise BoundaryError("config-install-shadow-appeared")
    for path, allowed in (
        (plan.config, (plan.desired,) if configured else (plan.before, plan.desired)),
        (plan.root / "blocked", (desired_state(SENTINEL),) if configured else ({"kind": "absent"}, desired_state(SENTINEL))),
        (plan.root / "cargo-default.toml", (desired_state(_defaults(plan)),) if configured else ({"kind": "absent"}, desired_state(_defaults(plan)))),
    ):
        if file_state(path)[0] not in allowed:
            raise BoundaryError("config-install-file-drift")


def apply_config(plan: ConfigPlan, *, approval: str) -> dict:
    plan.validate()
    if approval != plan.plan_id:
        raise BoundaryError("config-install-approval-mismatch")
    transaction = plan.root / TRANSACTION
    if not os.path.lexists(transaction) and build_config_plan(plan.home) != plan:
        raise BoundaryError("config-install-plan-drift")
    with install_lock(plan.root):
        fresh_transaction = not os.path.lexists(transaction)
        if not fresh_transaction:
            try:
                d = open_directory(transaction)
                try:
                    from .state import read_json
                    j = read_json(d, "journal.json")
                    if j.get("stage") == "rolled-back" and j.get("plan_id") != plan.plan_id:
                        fresh_transaction = True
                finally:
                    os.close(d)
            except Exception:
                pass

        if fresh_transaction:
            if build_config_plan(plan.home) != plan:
                raise BoundaryError("config-install-plan-drift")
            _, original = file_state(plan.config)
            ensure_directory(transaction)
            ensure_directory(plan.config.parent, private=False)
            atomic_file(transaction / "before.bin", original or b"", 0o600, file_state(transaction / "before.bin")[0])
            atomic_file(transaction / "after.bin", merge_include(original or b"", plan.root / "cargo-default.toml"),
                        0o600, file_state(transaction / "after.bin")[0])
            _write_journal(plan, "prepared")
        journal = _load(plan)
        if journal["stage"] in {"rolling-back", "rolled-back"}:
            raise BoundaryError("config-install-rollback-in-progress-or-complete")
        _, replacement = _verify_backup(plan)
        _check_targets(plan, configured=journal["stage"] == "configured")
        for path, raw, desired in (
            (plan.root / "blocked", SENTINEL, desired_state(SENTINEL)),
            (plan.root / "cargo-default.toml", _defaults(plan), desired_state(_defaults(plan))),
            (plan.config, replacement, plan.desired),
        ):
            _check_targets(plan)
            observed = file_state(path)[0]
            if observed != desired:
                atomic_file(path, raw, desired["mode"], observed)
        ConfigPolicy(plan.config.parent, plan.config, plan.root / "cargo-default.toml", plan.root / "blocked").check(plan.home, {})
        _write_journal(plan, "configured")
        return {"status": "configured", "installation_active": False, "plan_id": plan.plan_id}


def rollback_config(plan: ConfigPlan, *, approval: str) -> dict:
    plan.validate()
    if approval != plan.plan_id:
        raise BoundaryError("config-install-approval-mismatch")
    with install_lock(plan.root):
        if os.path.lexists(plan.root / "launcher-install.json"):
            from .entry import link_state, read_record, target
            launcher = read_record(plan.home)
            if (launcher["stage"] != "rolled-back"
                    or link_state(plan.home, target(plan.home, launcher["plan_id"])) != "absent"):
                raise BoundaryError("config-rollback-requires-launcher-rollback")
        journal = _load(plan)
        original, _ = _verify_backup(plan)
        _check_targets(plan, configured=journal["stage"] == "configured")
        if journal["stage"] == "rolled-back":
            if file_state(plan.config)[0] != plan.before:
                raise BoundaryError("config-install-file-drift")
            return {"status": "rolled-back", "installation_active": False}
        _write_journal(plan, "rolling-back")
        observed = file_state(plan.config)[0]
        if observed != plan.before:
            if plan.before["kind"] == "file":
                atomic_file(plan.config, original, plan.before["mode"], observed)
            else:
                parent = open_directory(plan.config.parent)
                try:
                    if file_state(plan.config)[0] != plan.desired:
                        raise BoundaryError("config-install-file-drift")
                    os.unlink(plan.config.name, dir_fd=parent)
                    os.fsync(parent)
                finally:
                    os.close(parent)
        # Keep backups, sentinel and inert include for audit/recovery. They no
        # longer affect Cargo once the original global configuration is restored.
        _write_journal(plan, "rolled-back")
        return {"status": "rolled-back", "installation_active": False}
