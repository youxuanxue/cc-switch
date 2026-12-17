"""Deterministic identity for the host-clean Go boundary implementation."""

from __future__ import annotations

import hashlib
import os
import shutil
import struct
import tempfile
from pathlib import Path


def implementation_digest(host_clean_script: Path) -> str:
    scripts_root = host_clean_script.resolve().parent
    package_root = scripts_root / "go_boundary"
    if not package_root.is_dir() or package_root.is_symlink():
        raise ValueError("Go boundary implementation package is unavailable")

    files = [
        scripts_root / "host_clean.py",
        scripts_root / "go-shim",
        *sorted(package_root.glob("*.py")),
    ]
    digest = hashlib.sha256()
    for path in files:
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"Go boundary implementation file is unavailable: {path}")
        relative = path.relative_to(scripts_root).as_posix().encode("utf-8")
        content = path.read_bytes()
        digest.update(struct.pack(">Q", len(relative)))
        digest.update(relative)
        digest.update(struct.pack(">Q", len(content)))
        digest.update(content)
    return digest.hexdigest()


def install_runtime(source_host_clean: Path, target: Path, expected_digest: str) -> None:
    """Install one immutable runtime version without replacing a live version."""
    if target.is_symlink():
        raise ValueError(f"runtime target is unsafe: {target}")
    if target.exists():
        if not target.is_dir():
            raise ValueError(f"runtime target is unsafe: {target}")
        if implementation_digest(target / "host_clean.py") != expected_digest:
            raise ValueError(f"runtime target digest mismatch: {target}")
        return

    parent = target.parent
    parent.mkdir(parents=True, exist_ok=True)
    if parent.is_symlink() or not parent.is_dir():
        raise ValueError(f"runtime parent is unsafe: {parent}")
    os.chmod(parent, 0o700)

    temporary = Path(tempfile.mkdtemp(prefix=".install-", dir=parent))
    try:
        source_root = source_host_clean.resolve().parent
        shutil.copy2(source_root / "host_clean.py", temporary / "host_clean.py")
        shutil.copy2(source_root / "go-shim", temporary / "go-shim")
        target_package = temporary / "go_boundary"
        target_package.mkdir()
        for source in sorted((source_root / "go_boundary").glob("*.py")):
            shutil.copy2(source, target_package / source.name)
        os.chmod(temporary / "go-shim", 0o755)
        if implementation_digest(temporary / "host_clean.py") != expected_digest:
            raise ValueError("copied runtime digest does not match the approved source")
        os.replace(temporary, target)
    finally:
        if temporary.exists():
            shutil.rmtree(temporary)
