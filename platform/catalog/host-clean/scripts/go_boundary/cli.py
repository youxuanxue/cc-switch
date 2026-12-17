"""Internal CLI used by host-clean and the installed `go` shim."""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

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


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="host-clean go")
    subparsers = parser.add_subparsers(dest="command", required=True)
    mount_parser = subparsers.add_parser("mount")
    mount_parser.add_argument("--home", default=str(Path.home()))
    mount_parser.add_argument("--json", action="store_true")
    run_parser = subparsers.add_parser("run")
    run_parser.add_argument("go_args", nargs=argparse.REMAINDER)
    cold_parser = subparsers.add_parser("cold")
    cold_parser.add_argument("go_args", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)

    try:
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
    except (ManifestError, RuntimeErrorBoundary, OSError, ValueError) as exc:
        print(f"host-clean go: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
