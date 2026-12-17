"""Read-only verification of the installer-owned transparent Cargo launcher."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shlex
import stat

from .artifact import payload_digest, private_digest, valid_digest
from .state import BoundaryError, STATE_RELATIVE, open_directory, private_directory, read_json


JOURNAL = "launcher-install.json"


def script(home: Path, core: dict) -> bytes:
    runtime = home / STATE_RELATIVE / "runtimes" / core["runtime_digest"] / "cargo-entry.py"
    return ("#!/bin/sh\nexec " + shlex.quote(core["python"]["path"]) + " -I -B "
            + shlex.quote(str(runtime)) + ' "$@"\n').encode("utf-8")


def read_record(home: Path) -> dict:
    root = open_directory(home / STATE_RELATIVE)
    try:
        private_directory(root)
        value = read_json(root, JOURNAL)
    finally:
        os.close(root)
    plan = value.get("plan")
    if (set(value) != {"schema", "plan_id", "plan", "stage"}
            or type(value["schema"]) is not int or value["schema"] != 1
            or not isinstance(plan, dict) or set(plan) != {"core", "implementation_digest"}
            or not valid_digest(plan["implementation_digest"])
            or not isinstance(plan["core"], dict) or plan["core"].get("home") != str(home)
            or payload_digest(plan) != value["plan_id"]
            or value["stage"] not in {"prepared", "staged", "linked", "rolling-back", "rolled-back"}):
        raise BoundaryError("cargo-launcher-journal-invalid")
    return value


def target(home: Path, plan_id: str) -> Path:
    if not valid_digest(plan_id):
        raise BoundaryError("cargo-launcher-plan-invalid")
    return home / STATE_RELATIVE / "launchers" / plan_id / "cargo"


def link_state(home: Path, destination: Path) -> str:
    path = home / ".local/bin/cargo"
    parent = -1
    try:
        parent = open_directory(path.parent)
        info = os.fstat(parent)
        if info.st_uid != os.getuid() or info.st_mode & 0o022:
            raise BoundaryError("cargo-launcher-unsafe-bin")
        info = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
        if not stat.S_ISLNK(info.st_mode) or os.readlink(path.name, dir_fd=parent) != str(destination):
            raise BoundaryError("cargo-launcher-foreign-entry")
        return "owned"
    except FileNotFoundError:
        return "absent"
    finally:
        if parent >= 0:
            os.close(parent)


def verify_script(home: Path, core: dict, plan_id: str) -> Path:
    path = target(home, plan_id)
    parent = open_directory(path.parent)
    try:
        private_directory(parent)
        if set(os.listdir(parent)) != {"cargo"} or stat.S_IMODE(os.stat("cargo", dir_fd=parent, follow_symlinks=False).st_mode) != 0o700:
            raise BoundaryError("cargo-launcher-artifact-drift")
    finally:
        os.close(parent)
    if private_digest(path) != hashlib.sha256(script(home, core)).hexdigest():
        raise BoundaryError("cargo-launcher-artifact-drift")
    return path


def verify_launcher(home: Path, core: dict) -> None:
    record = read_record(home)
    if record["stage"] != "linked" or record["plan"]["core"] != core:
        raise BoundaryError("cargo-launcher-not-current")
    path = verify_script(home, core, record["plan_id"])
    if link_state(home, path) != "owned":
        raise BoundaryError("cargo-launcher-missing")
