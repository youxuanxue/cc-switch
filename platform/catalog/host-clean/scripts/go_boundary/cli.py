"""Internal CLI used by host-clean and the installed `go` shim."""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

from .install import InstallError, apply_install, build_install_plan
from .migration import apply_migration, build_migration_plan
from .manifest import ManifestError, load_manifest
from .mount import ensure_mounted
from .probe import probe_volume
from .runtime import RuntimeErrorBoundary, run_cold, run_go


def _emit(payload: dict, as_json: bool) -> None:
    if as_json:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return
    print(" ".join(f"{key}={value}" for key, value in payload.items()))


def _strip_separator(args: list[str]) -> list[str]:
    return args[1:] if args[:1] == ["--"] else args


def main(argv: list[str], *, host_clean_script: Path) -> int:
    parser = argparse.ArgumentParser(prog="host-clean go")
    subparsers = parser.add_subparsers(dest="command", required=True)
    plan_parser = subparsers.add_parser("plan")
    plan_parser.add_argument("--home", default=str(Path.home()))
    plan_parser.add_argument("--json", action="store_true")
    apply_parser = subparsers.add_parser("apply")
    apply_parser.add_argument("--home", default=str(Path.home()))
    apply_parser.add_argument("--approve", required=True)
    apply_parser.add_argument("--json", action="store_true")
    migrate_parser = subparsers.add_parser("migrate")
    migrate_subparsers = migrate_parser.add_subparsers(dest="migrate_command", required=True)
    migrate_plan_parser = migrate_subparsers.add_parser("plan")
    migrate_plan_parser.add_argument("--home", default=str(Path.home()))
    migrate_plan_parser.add_argument("--json", action="store_true")
    migrate_apply_parser = migrate_subparsers.add_parser("apply")
    migrate_apply_parser.add_argument("--home", default=str(Path.home()))
    migrate_apply_parser.add_argument("--approve", required=True)
    migrate_apply_parser.add_argument("--json", action="store_true")
    mount_parser = subparsers.add_parser("mount")
    mount_parser.add_argument("--home", default=str(Path.home()))
    mount_parser.add_argument("--json", action="store_true")
    run_parser = subparsers.add_parser("run")
    run_parser.add_argument("go_args", nargs=argparse.REMAINDER)
    cold_parser = subparsers.add_parser("cold")
    cold_parser.add_argument("go_args", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)

    try:
        if args.command == "migrate":
            plan = build_migration_plan(
                home=Path(args.home),
                host_clean_script=host_clean_script,
            )
            if args.migrate_command == "plan":
                _emit(plan.to_dict(), args.json)
                return 0 if plan.status != "blocked" else 1
            payload = apply_migration(
                plan,
                approval=args.approve,
                host_clean_script=host_clean_script,
            )
            _emit(payload, args.json)
            return 0
        if args.command in {"plan", "apply"}:
            plan = build_install_plan(
                home=Path(args.home),
                host_clean_script=host_clean_script,
            )
            if args.command == "plan":
                _emit(plan.to_dict(), args.json)
                return 0
            payload = apply_install(
                plan,
                approval=args.approve,
                host_clean_script=host_clean_script,
            )
            _emit(payload, args.json)
            return 0
        if args.command == "mount":
            home = Path(args.home).expanduser().resolve()
            manifest = load_manifest(home)
            result = ensure_mounted(
                manifest,
                probe=lambda reference: probe_volume(reference),
            )
            payload = {"status": "mounted" if result.ok else "failed", "noop": result.noop}
            if result.problem:
                payload["problem"] = result.problem
            _emit(payload, args.json)
            return 0 if result.ok else 1
        caller_cwd = os.environ.get("HOST_CLEAN_GO_CWD") or os.getcwd()
        go_args = _strip_separator(args.go_args)
        if args.command == "run":
            return run_go(Path.home(), go_args, cwd=caller_cwd)
        return run_cold(Path.home(), go_args, cwd=caller_cwd)
    except (InstallError, ManifestError, RuntimeErrorBoundary, OSError, ValueError) as exc:
        print(f"host-clean go: {exc}", file=sys.stderr)
        return 1
