"""Read-only verification shared by runtime publication and installed loading."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path

from .state import BoundaryError, open_directory, private_directory, private_file, read_json


RUNTIME_FILES = tuple(sorted(
    ["cargo-entry.py"] + ["cargo_boundary/" + name + ".py" for name in (
        "__init__", "admission", "artifact", "entry", "loader", "configuration", "dispatch", "install", "invocation",
        "provision", "runtime", "state", "targets",
    )] + ["go_boundary/" + name + ".py" for name in ("__init__", "model", "probe")]
))


def payload_digest(value: dict) -> str:
    return hashlib.sha256((json.dumps(value, sort_keys=True, ensure_ascii=True) + "\n").encode()).hexdigest()


def valid_digest(value: object) -> bool:
    return isinstance(value, str) and len(value) == 64 and all(char in "0123456789abcdef" for char in value)


def private_digest(path: Path) -> str:
    parent = open_directory(path.parent)
    descriptor = -1
    try:
        descriptor = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        private_file(descriptor)
        value = hashlib.sha256()
        with os.fdopen(descriptor, "rb", closefd=False) as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                value.update(chunk)
        return value.hexdigest()
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        os.close(parent)


def verify_artifact(path: Path, expected_digest: str) -> dict:
    if not valid_digest(expected_digest):
        raise BoundaryError("cargo-runtime-invalid-digest")
    root = open_directory(path)
    try:
        private_directory(root)
        top_level = {Path(name).parts[0] for name in RUNTIME_FILES} | {"runtime.json"}
        if set(os.listdir(root)) != top_level:
            raise BoundaryError("cargo-runtime-unexpected-content")
        manifest = read_json(root, "runtime.json")
        files = manifest.get("files")
        if (set(manifest) != {"schema", "files"} or type(manifest["schema"]) is not int or manifest["schema"] != 1
                or not isinstance(files, dict) or set(files) != set(RUNTIME_FILES)
                or not all(valid_digest(value) for value in files.values())
                or payload_digest(manifest) != expected_digest):
            raise BoundaryError("cargo-runtime-manifest-mismatch")
        for package in ("cargo_boundary", "go_boundary"):
            directory = open_directory(path / package)
            try:
                private_directory(directory)
                names = {Path(name).name for name in RUNTIME_FILES if Path(name).parent.name == package}
                if set(os.listdir(directory)) != names:
                    raise BoundaryError("cargo-runtime-unexpected-content")
            finally:
                os.close(directory)
        for name, expected in files.items():
            if private_digest(path / name) != expected:
                raise BoundaryError("cargo-runtime-content-mismatch")
        return manifest
    finally:
        os.close(root)
