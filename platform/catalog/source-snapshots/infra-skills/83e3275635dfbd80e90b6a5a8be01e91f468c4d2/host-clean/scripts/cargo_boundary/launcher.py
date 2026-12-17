"""Initial transparent entry publication, without editing shell/IDE PATH settings.

Unknown files are preserved. Publication is inert until runtime activation;
bootstrap rollback removes only the journal-bound symlink, never rustup's link.
"""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path

from . import entry
from .artifact import RUNTIME_FILES, payload_digest
from .install import atomic_file, desired_state, encoded, ensure_directory, file_state, install_lock
from .loader import verify_core
from .state import BoundaryError, STATE_RELATIVE, open_directory


def implementation_digest() -> str:
    files = {}
    for name in (*RUNTIME_FILES, "cargo_boundary/install.py", "cargo_boundary/launcher.py"):
        observed, raw = file_state(Path(__file__).parent.parent / name)
        if raw is None:
            raise BoundaryError("cargo-launcher-source-unavailable")
        files[name] = observed["sha256"]
    return payload_digest(files)


@dataclass(frozen=True)
class LauncherPlan:
    home: Path
    payload_json: str

    @property
    def payload(self) -> dict:
        return json.loads(self.payload_json)

    @property
    def plan_id(self) -> str:
        return payload_digest(self.payload)


def _verify(plan: LauncherPlan, approval: str) -> None:
    payload = plan.payload
    if not isinstance(payload, dict) or set(payload) != {"core", "implementation_digest"}:
        raise BoundaryError("cargo-launcher-plan-invalid")
    if approval != plan.plan_id:
        raise BoundaryError("cargo-launcher-approval-mismatch")
    if payload["implementation_digest"] != implementation_digest():
        raise BoundaryError("cargo-launcher-implementation-changed")
    verify_core(plan.home, payload["core"])


def build_launcher_plan(home: Path, core: dict) -> LauncherPlan:
    verify_core(home, core)
    plan = LauncherPlan(home, encoded({"core": core, "implementation_digest": implementation_digest()}).decode())
    if any(os.path.lexists(home / STATE_RELATIVE / name) for name in (entry.JOURNAL, "installation.json")):
        raise BoundaryError("cargo-launcher-already-started")
    if entry.link_state(home, entry.target(home, plan.plan_id)) != "absent":
        raise BoundaryError("cargo-launcher-unowned-entry")
    if os.path.lexists(entry.target(home, plan.plan_id).parent):
        raise BoundaryError("cargo-launcher-unowned-artifact")
    return plan


def _record(plan: LauncherPlan, stage: str) -> dict:
    return {"schema": 1, "plan_id": plan.plan_id, "plan": plan.payload, "stage": stage}


def _write(plan: LauncherPlan, stage: str, before: dict) -> None:
    path = plan.home / STATE_RELATIVE / entry.JOURNAL
    atomic_file(path, encoded(_record(plan, stage)), 0o600, before)


def _load(plan: LauncherPlan) -> dict:
    value = entry.read_record(plan.home)
    if value != _record(plan, value["stage"]):
        raise BoundaryError("cargo-launcher-plan-mismatch")
    return value


def publish_launcher(plan: LauncherPlan, *, approval: str) -> dict:
    _verify(plan, approval)
    home, core = plan.home, plan.payload["core"]
    root, path = home / STATE_RELATIVE, entry.target(home, plan.plan_id)
    journal = root / entry.JOURNAL
    with install_lock(root):
        _verify(plan, approval)
        fresh_journal = not os.path.lexists(journal)
        if not fresh_journal:
            try:
                rec = entry.read_record(home)
                if rec.get("stage") == "rolled-back":
                    fresh_journal = True
            except Exception:
                pass
        if fresh_journal:
            if entry.link_state(home, path) != "absent" or os.path.lexists(path.parent):
                raise BoundaryError("cargo-launcher-unowned-entry")
            _write(plan, "prepared", file_state(journal)[0])
        record = _load(plan)
        if record["stage"] in {"rolling-back", "rolled-back"}:
            raise BoundaryError("cargo-launcher-rollback-in-progress")
        if record["stage"] == "prepared":
            ensure_directory(path.parent)
            if set(os.listdir(path.parent)) - {"cargo"}:
                raise BoundaryError("cargo-launcher-unexpected-content")
            expected = desired_state(entry.script(home, core), 0o700)
            observed, _ = file_state(path)
            if observed == {"kind": "absent"}:
                atomic_file(path, entry.script(home, core), 0o700, observed)
            elif observed != expected:
                raise BoundaryError("cargo-launcher-artifact-drift")
            entry.verify_script(home, core, plan.plan_id)
            _verify(plan, approval)
            _write(plan, "staged", file_state(journal)[0])
            record = _load(plan)
        if record["stage"] == "staged":
            entry.verify_script(home, core, plan.plan_id)
            ensure_directory(home / ".local/bin", private=False)
            if entry.link_state(home, path) == "absent":
                parent = open_directory(home / ".local/bin")
                try:
                    os.symlink(str(path), "cargo", dir_fd=parent)
                    os.fsync(parent)
                finally:
                    os.close(parent)
            _verify(plan, approval)
            _write(plan, "linked", file_state(journal)[0])
        entry.verify_launcher(home, core)
        return {"status": "linked", "plan_id": plan.plan_id, "runtime_active": False}


def resume_launcher_plan(home: Path, *, approval: str) -> LauncherPlan:
    record = entry.read_record(home)
    plan = LauncherPlan(home, encoded(record["plan"]).decode())
    _verify(plan, approval)
    return plan


def rollback_launcher(plan: LauncherPlan, *, approval: str) -> dict:
    _verify(plan, approval)
    home = plan.home
    root, path = home / STATE_RELATIVE, entry.target(home, plan.plan_id)
    journal = root / entry.JOURNAL
    with install_lock(root):
        _verify(plan, approval)
        record = _load(plan)
        state = entry.link_state(home, path)
        if record["stage"] == "linked" and state != "owned":
            raise BoundaryError("cargo-launcher-missing")
        if record["stage"] == "rolled-back":
            if state != "absent":
                raise BoundaryError("cargo-launcher-rollback-drift")
            return {"status": "rolled-back"}
        if record["stage"] in {"staged", "linked"}:
            entry.verify_script(home, plan.payload["core"], plan.plan_id)
        if record["stage"] != "rolling-back":
            _write(plan, "rolling-back", file_state(journal)[0])
        if entry.link_state(home, path) == "owned":
            parent = open_directory(home / ".local/bin")
            try:
                if os.readlink("cargo", dir_fd=parent) != str(path):
                    raise BoundaryError("cargo-launcher-foreign-entry")
                os.unlink("cargo", dir_fd=parent)
                os.fsync(parent)
            finally:
                os.close(parent)
        _write(plan, "rolled-back", file_state(journal)[0])
        return {"status": "rolled-back"}
