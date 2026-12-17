"""Check Cargo configuration without changing precedence or exposing values.

The managed include is the only permitted persistent output setting. User
includes/aliases and command wrappers require qualification, never guesswork.
"""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import os
from pathlib import Path
import stat

try:
    import tomllib
except ImportError:
    tomllib = None

from .state import BoundaryError, open_directory, private_file


MAX_CONFIG_BYTES = 1024 * 1024
OUTPUT_KEYS = frozenset({"target-dir", "build-dir"})
SAFE_BUILD_KEYS = frozenset({"jobs", "target", "incremental", "dep-info-basedir"})
ENVIRONMENT_OVERRIDES = frozenset({
    "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR",
    "RUSTC", "RUSTDOC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS", "RUSTDOCFLAGS",
    "CARGO_ENCODED_RUSTFLAGS", "CARGO_ENCODED_RUSTDOCFLAGS", "CARGO_BUILD_RUSTC", "CARGO_BUILD_RUSTDOC",
    "CARGO_BUILD_RUSTFLAGS", "CARGO_BUILD_RUSTDOCFLAGS", "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER", "RUST_TARGET_PATH",
    "CARGO", "RUSTFMT", "CLIPPY_ARGS", "CLIPPY_CONF_DIR",
    "CARGO_BUILD_ARTIFACT_DIR", "CARGO_BUILD_OUT_DIR",
})


def read_config(path: Path) -> tuple[dict, bytes | None]:
    result = {"path": str(path)}
    parent = descriptor = -1
    try:
        parent = open_directory(path.parent)
        descriptor = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        info = os.fstat(descriptor)
        if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_CONFIG_BYTES:
            return dict(result, status="unsafe-or-oversized"), None
        with os.fdopen(descriptor, "rb", closefd=False) as stream:
            raw = stream.read(MAX_CONFIG_BYTES + 1)
        if len(raw) > MAX_CONFIG_BYTES:
            return dict(result, status="unsafe-or-oversized"), None
        return dict(result, status="read", sha256=hashlib.sha256(raw).hexdigest()), raw
    except FileNotFoundError:
        return dict(result, status="missing"), None
    except (OSError, BoundaryError):
        return dict(result, status="unreadable-or-linked"), None
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        if parent >= 0:
            os.close(parent)


def parse_config(raw: bytes) -> dict:
    if tomllib is None:
        raise BoundaryError("toml-parser-unavailable")
    try:
        return tomllib.loads(raw.decode("utf-8"))
    except (ValueError, UnicodeError) as exc:
        raise BoundaryError("cargo-config-unparsed") from exc


def target_requires_review(target: object) -> bool:
    return not isinstance(target, dict) or any(
        not isinstance(settings, dict) or set(settings) - {"linker", "ar"}
        for settings in target.values()
    )


def review_keys(value: dict) -> list[str]:
    keys = []
    build = value.get("build", {})
    if not isinstance(build, dict):
        raise BoundaryError("cargo-config-unparsed")
    keys.extend("build." + key for key in set(build) - SAFE_BUILD_KEYS)
    keys.extend(key for key in ("include", "alias", "env", "unstable") if key in value)
    if target_requires_review(value.get("target", {})):
        keys.append("target")
    return sorted(keys)


def config_paths(cargo_home: Path, directories: list[Path]) -> list[Path]:
    roots = {cargo_home}
    for directory in directories:
        roots.update(parent / ".cargo" for parent in (directory, *directory.parents))
    return sorted(root / name for root in roots for name in ("config", "config.toml"))


def check_environment(env: dict[str, str], cargo_home: Path) -> None:
    if "CARGO_HOME" in env and env["CARGO_HOME"] != str(cargo_home):
        raise BoundaryError("caller-cargo-home-override")
    if any(name in ENVIRONMENT_OVERRIDES or name.startswith(("CARGO_ALIAS_", "CARGO_TARGET_", "CARGO_UNSTABLE_"))
           for name in env):
        raise BoundaryError("caller-cargo-environment-override")
    if any(name.startswith("HOST_CLEAN_CARGO_") for name in env):
        raise BoundaryError("nested-task-requires-owner")


@dataclass(frozen=True)
class ConfigPolicy:
    cargo_home: Path
    global_config: Path
    managed_include: Path
    blocked: Path

    def check(self, cwd: Path, env: dict[str, str], *, workspace: Path | None = None) -> dict[str, str]:
        """Return a digest snapshot; all file content stays in this process."""
        check_environment(env, self.cargo_home)
        if self.global_config not in {self.cargo_home / "config", self.cargo_home / "config.toml"}:
            raise BoundaryError("invalid-global-config-binding")
        directories = [cwd] + ([workspace] if workspace is not None else [])
        snapshot = {}
        include_seen = False
        for path in config_paths(self.cargo_home, directories):
            evidence, raw = read_config(path)
            if raw is None:
                if evidence["status"] != "missing" or path == self.global_config:
                    raise BoundaryError("cargo-config-unavailable")
                snapshot[str(path)] = "missing"
                continue
            value = parse_config(raw)
            snapshot[str(path)] = evidence["sha256"]
            if path.parent == self.cargo_home and path != self.global_config:
                raise BoundaryError("ambiguous-global-cargo-config")
            include = value.get("include")
            if path == self.global_config:
                if include != [str(self.managed_include)]:
                    raise BoundaryError("managed-include-missing-or-changed")
                include_seen = True
                value = {key: item for key, item in value.items() if key != "include"}
            # Target linker/ar settings do not control cache outputs. Runners and
            # injected compiler flags remain unqualified, even in unused triples.
            if target_requires_review(value.get("target", {})):
                raise BoundaryError("cargo-target-command-not-qualified")
            unsafe = review_keys({key: item for key, item in value.items() if key != "target"})
            if unsafe:
                raise BoundaryError("cargo-config-override-or-command-not-qualified")
        if not include_seen:
            raise BoundaryError("managed-include-missing-or-changed")
        evidence, raw = read_config(self.managed_include)
        expected = {"build": {key: str(self.blocked / "target") for key in OUTPUT_KEYS}}
        if raw is None or parse_config(raw) != expected:
            raise BoundaryError("managed-default-changed")
        snapshot[str(self.managed_include)] = evidence["sha256"]
        parent = open_directory(self.blocked.parent)
        try:
            descriptor = os.open(self.blocked.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
            try:
                private_file(descriptor)
                info = os.fstat(descriptor)
                snapshot[str(self.blocked)] = f"file:{info.st_dev}:{info.st_ino}"
            finally:
                os.close(descriptor)
        finally:
            os.close(parent)
        return snapshot
