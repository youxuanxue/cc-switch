---
name: host-clean
description: >-
  Manage macOS disk boundaries for Go and Cargo build caches (DevCache sparse bundle, Cargo target GC, Go cache boundary). Use when checking disk bounds, diagnosing Go or Cargo cache escapes, or reclaiming Rust/Go build artifacts.
---

# host-clean

Keeps Go and Cargo build/module caches inside bounded macOS DevCache storage so heavy Rust/Go workspaces do not fill the root disk.

> Note: AI CLI session cleanup is now built directly into CC Switch (`sessions` module) and is no longer part of `host-clean`.

## Components

- **Cargo boundary** (`scripts/cargo-entry.py`, `scripts/cargo_boundary/`): routes `CARGO_TARGET_DIR` / Cargo caches into the bounded DevCache volume, checks admission and layout health, and runs target GC (`gc.py`).
- **Go boundary** (`scripts/go-shim`, `scripts/go_boundary/`): keeps `GOPATH` / `GOCACHE` / `GOMODCACHE` on the mounted DevCache volume and verifies mount/PATH invariants (`check.py`, `mount.py`, `probe.py`).

## Quick checks

```sh
# Check Cargo boundary status & disk usage
python3 scripts/cargo-entry.py --help

# Check Go boundary status
python3 -m go_boundary.cli check
```

## Safety rules

- Never delete user source code or uncommitted git worktrees.
- Read-only status/doctor checks run without modifying host mounts or LaunchAgents.
- Destructive cache GC or repair actions require explicit confirmation.
