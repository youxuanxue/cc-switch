"""Semantic GOFLAGS merging without corrupting quoted flag values."""

from __future__ import annotations

import shlex


def merge_trimpath(existing: str) -> str:
    try:
        tokens = shlex.split(existing, posix=True)
    except ValueError as exc:
        raise ValueError(f"cannot parse existing GOFLAGS: {exc}") from exc
    kept = [token for token in tokens if token != "-trimpath"]
    return shlex.join([*kept, "-trimpath"])
