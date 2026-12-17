#!/usr/bin/env python3
"""Run only from the installer-owned snapshot using Python -I -B."""

import sys
from pathlib import Path


if not sys.flags.isolated or not sys.dont_write_bytecode:
    print("host-clean cargo: isolated-runtime-required", file=sys.stderr)
    raise SystemExit(1)

runtime_root = Path(__file__).resolve().parent
sys.path.insert(0, str(runtime_root))
from cargo_boundary.loader import main

raise SystemExit(main(runtime_root, sys.argv[1:]))
