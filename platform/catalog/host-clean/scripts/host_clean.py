#!/usr/bin/env python3
"""Minimal Go & Cargo cache-boundary helper for multi-machine development hosts."""

from __future__ import annotations

import argparse
import json
import os
import shlex
import shutil
import sys
import tempfile
import time
from pathlib import Path

DEFAULT_CACHE_ROOT = Path("/Volumes/DevCache")
FALLBACK_CACHE_ROOT = Path.home() / ".cache" / "dev-boundary"

SUBDIRS = {
    "go_build": "go/build",
    "go_mod": "go/mod",
    "go_tmp": "go/tmp",
    "golangci_lint": "golangci-lint",
    "cargo_target": "cargo/target",
}

CLEANABLE_KEYS = ("go_build", "go_tmp", "golangci_lint", "cargo_target")


def resolve_root(raw: str | None) -> Path:
    if raw:
        return Path(raw).expanduser().resolve()
    env_root = os.environ.get("HOST_CLEAN_CACHE_ROOT")
    if env_root:
        return Path(env_root).expanduser().resolve()
    if DEFAULT_CACHE_ROOT.is_dir():
        return DEFAULT_CACHE_ROOT
    return FALLBACK_CACHE_ROOT


def dir_bytes(path: Path) -> int:
    if not path.exists():
        return 0
    if path.is_file() or path.is_symlink():
        try:
            return path.lstat().st_size
        except OSError:
            return 0
    total = 0
    for root, _, files in os.walk(path):
        for name in files:
            try:
                total += (Path(root) / name).lstat().st_size
            except OSError:
                pass
    return total


def env_map(root: Path) -> dict[str, str]:
    return {
        "GOCACHE": str(root / SUBDIRS["go_build"]),
        "GOMODCACHE": str(root / SUBDIRS["go_mod"]),
        "GOTMPDIR": str(root / SUBDIRS["go_tmp"]),
        "GOLANGCI_LINT_CACHE": str(root / SUBDIRS["golangci_lint"]),
        "CARGO_TARGET_DIR": str(root / SUBDIRS["cargo_target"]),
    }


def cmd_status(args: argparse.Namespace) -> int:
    root = resolve_root(args.root)
    exists = root.is_dir()
    writable = exists and os.access(root, os.W_OK)
    usage = {
        key: dir_bytes(root / rel) if exists else 0
        for key, rel in SUBDIRS.items()
    }
    expected = env_map(root)
    active_env = {k: os.environ.get(k, "") for k in expected}
    payload = {
        "cache_root": str(root),
        "exists": exists,
        "writable": writable,
        "total_bytes": sum(usage.values()),
        "usage_bytes": usage,
        "expected_env": expected,
        "active_env": active_env,
        "env_aligned": all(active_env[k] == v for k, v in expected.items()),
    }
    if args.json:
        print(json.dumps(payload, indent=2, sort_keys=True))
    else:
        print(f"cache_root: {root} (exists={exists}, writable={writable})")
        print(f"total_mb:   {payload['total_bytes'] / (1024 * 1024):.1f}")
        for key, size in usage.items():
            print(f"  {key:15s}: {size / (1024 * 1024):7.1f} MB")
        print(f"env_aligned: {payload['env_aligned']}")
    return 0 if writable else 1


def cmd_env(args: argparse.Namespace) -> int:
    root = resolve_root(args.root)
    if args.init:
        for rel in SUBDIRS.values():
            (root / rel).mkdir(parents=True, exist_ok=True)
    for key, value in env_map(root).items():
        print(f"export {key}={shlex.quote(value)}")
    return 0


def _reclaim_children(directory: Path, *, cutoff: float, dry_run: bool) -> tuple[int, int]:
    removed_count = 0
    reclaimed_bytes = 0
    if not directory.is_dir() or directory.is_symlink():
        return 0, 0
    for child in sorted(directory.iterdir()):
        try:
            mtime = child.lstat().st_mtime
        except OSError:
            continue
        if mtime > cutoff:
            continue
        size = dir_bytes(child)
        if not dry_run:
            if child.is_dir() and not child.is_symlink():
                shutil.rmtree(child, ignore_errors=True)
            else:
                try:
                    child.unlink()
                except OSError:
                    pass
        removed_count += 1
        reclaimed_bytes += size
    return removed_count, reclaimed_bytes


def cmd_clean(args: argparse.Namespace) -> int:
    root = resolve_root(args.root)
    if not root.is_dir():
        print(f"host-clean: cache root does not exist: {root}", file=sys.stderr)
        return 1
    cutoff = time.time() - max(args.days, 0) * 86400
    keys = list(CLEANABLE_KEYS)
    if args.include_go_mod:
        keys.append("go_mod")
    summary: dict[str, dict[str, int]] = {}
    total_bytes = 0
    total_items = 0
    for key in keys:
        count, size = _reclaim_children(root / SUBDIRS[key], cutoff=cutoff, dry_run=args.dry_run)
        summary[key] = {"items": count, "bytes": size}
        total_items += count
        total_bytes += size
    payload = {
        "cache_root": str(root),
        "days": args.days,
        "dry_run": args.dry_run,
        "reclaimed_items": total_items,
        "reclaimed_bytes": total_bytes,
        "details": summary,
    }
    if args.json:
        print(json.dumps(payload, indent=2, sort_keys=True))
    else:
        mode = "dry-run" if args.dry_run else "cleaned"
        print(f"host-clean ({mode}): {total_items} items, {total_bytes / (1024 * 1024):.1f} MB under {root}")
    return 0


def cmd_selftest(_: argparse.Namespace) -> int:
    with tempfile.TemporaryDirectory(prefix="host-clean-test-") as tmp:
        root = Path(tmp) / "cache"
        ns_init = argparse.Namespace(root=str(root), init=True)
        assert cmd_env(ns_init) == 0
        for rel in SUBDIRS.values():
            assert (root / rel).is_dir()
        sample = root / SUBDIRS["cargo_target"] / "stale-artifact"
        sample.write_bytes(b"x" * 1024)
        old_time = time.time() - 3 * 86400
        os.utime(sample, (old_time, old_time))
        assert cmd_clean(argparse.Namespace(root=str(root), days=1, dry_run=True, include_go_mod=False, json=True)) == 0
        assert sample.exists(), "dry-run must not delete files"
        assert cmd_clean(argparse.Namespace(root=str(root), days=1, dry_run=False, include_go_mod=False, json=True)) == 0
        assert not sample.exists(), "clean should remove stale entries"
        assert cmd_status(argparse.Namespace(root=str(root), json=True)) == 0
    print("host-clean selftest: PASS")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Go & Cargo cache-boundary helper.")
    sub = parser.add_subparsers(dest="command", required=True)

    p_status = sub.add_parser("status", help="Inspect cache root usage and environment alignment")
    p_status.add_argument("--root", help="Override cache root (default: $HOST_CLEAN_CACHE_ROOT, /Volumes/DevCache, or ~/.cache/dev-boundary)")
    p_status.add_argument("--json", action="store_true")
    p_status.set_defaults(func=cmd_status)

    p_env = sub.add_parser("env", help="Print shell exports for Go & Cargo cache boundary")
    p_env.add_argument("--root", help="Override cache root")
    p_env.add_argument("--init", action="store_true", help="Create cache subdirectories if missing")
    p_env.set_defaults(func=cmd_env)

    p_clean = sub.add_parser("clean", help="Reclaim stale Go/Cargo cache entries under cache root")
    p_clean.add_argument("--root", help="Override cache root")
    p_clean.add_argument("--days", type=int, default=14, help="Remove entries older than N days (default: 14)")
    p_clean.add_argument("--include-go-mod", action="store_true", help="Also reclaim GOMODCACHE entries")
    p_clean.add_argument("--dry-run", action="store_true", help="Report what would be reclaimed without deleting")
    p_clean.add_argument("--json", action="store_true")
    p_clean.set_defaults(func=cmd_clean)

    p_test = sub.add_parser("selftest", help="Run self-contained tests")
    p_test.set_defaults(func=cmd_selftest)
    return parser


def main() -> int:
    args = build_parser().parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
