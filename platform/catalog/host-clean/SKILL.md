---
name: host-clean
description: >-
  Use when checking this Mac's disk bounds, diagnosing Go or Cargo cache
  escapes, cleaning inactive Claude Code, Codex, Cursor, Pi, DeepSeek Harness,
  Gemini CLI, Grok Build, OpenCode, OpenClaw, Hermes, or CodeG sessions,
  reducing CC Switch session counts, reclaiming helper-owned worktrees, Cargo
  target GC (retire/idle/soft-trim/orphan), or replacing session-cleanup /
  cargo pin-sweep / Go cache doctor.
---

# Host Clean

This skill is the only owner for this machine's disk bounds and lifecycle reclaim. Do not recreate ad hoc cleanup, pin lists, or cache-gc scripts. There is no `session-cleanup` skill.

Run the deterministic helper first. The model only decides whether the user's intent warrants `apply` and whether a `doctor` blocker needs a human.

```bash
python3 host-clean/scripts/host_clean.py --help
python3 <host-clean-skill-dir>/scripts/host_clean.py doctor --json
```

## Doctor

`doctor` is read-only. It verifies the installed Go Volume identity, 96 GiB quota, zero reserve, mount path, guard symlinks, native Go environment, shim, login LaunchAgent, and Spotlight / Time Machine exclusions. It also lists legacy Go build/module caches, `golangci-lint` caches that are not bound by the lint guard, Cargo `src-tauri/target` escapes under `<home>/Codes`, and leftover cc-switch pin/gc files. Missing bounds are `not_installed`, not drift. Doctor never mounts, creates, repairs, or deletes anything.

## Go Bound

The approved Go boundary is a single unencrypted APFS `DevCache` Volume with a hard 96 GiB quota and no reserve. Cache contents are rebuildable, so the quota is the bound; the volume has no passphrase. `GOCACHE`, `GOMODCACHE`, and `GOTMPDIR` use UUID-bound guard symlinks; native `go env -w` protects direct Go invocations, while `~/.local/bin/go` adds mount verification, caller override protection, exact `GOTOOLCHAIN` selection from the nearest `go.mod`, activity locking, and one bounded recovery retry.

`golangci-lint` keeps a separate cache, bound by redirecting its fixed default path (`~/Library/Caches/golangci-lint`) with a guard symlink rather than an environment variable, so every invocation lands in DevCache regardless of caller. That target sits at the DevCache **mount root**, not under the identity root, matching the path quota-pressure recovery clears. Install reports the guard in the plan and records it in the manifest; `check` verifies it only once a manifest declares it, so an installation predating the guard is not drift. Replacing an existing cache directory deletes its regenerable contents, which the plan states as its own action.

When an existing managed 64 GiB volume must move to the 96 GiB boundary, generate and inspect a migration plan first:

```bash
python3 <host-clean-skill-dir>/scripts/host_clean.py go migrate plan --json
```

A managed Cargo installation blocks migration until a verified Cargo volume transition is available; Go migration alone cannot rebind Cargo ownership. The migration creates a new unencrypted 96 GiB APFS volume in the same container, copies the cache, verifies it, renames the old volume to an unmounted rollback name, and switches the new volume into `/Volumes/DevCache`. It retains the old volume for rollback and finishes through the normal Go installer verification. Apply only the exact approved plan:

```bash
python3 <host-clean-skill-dir>/scripts/host_clean.py go migrate apply --approve <plan_id> --json
```

Always generate a fresh read-only plan first:

```bash
python3 <host-clean-skill-dir>/scripts/host_clean.py go plan --json
```

The plan resolves the current Data Volume container UUID, real Go binary, exact quota, mount, guard paths, immutable runtime target, LaunchAgent, exclusions, legacy caches, and both the current and desired Go environment. It returns a `plan_id` bound to those values. Creating the unencrypted Volume, changing `go env`, installing the shim, and authorizing the Time Machine volume exclusion are a high-risk external-state gate. Do not run apply without explicit human approval of that exact plan:

```bash
python3 <host-clean-skill-dir>/scripts/host_clean.py go apply --approve <plan_id> --json
```

Apply takes an exclusive cross-process install lock, re-resolves the full plan, and rejects any drift after approval. The Volume is created without a passphrase. If the Volume is not already excluded from Time Machine, apply presents one macOS administrator dialog whose elevated shell command is limited to `tmutil addexclusion -v` for the plan-bound mount path; the path is passed separately and shell-quoted by AppleScript, and the exact Volume UUID, lock, and mount state are revalidated before and after authorization. Apply fails unless a read-back confirms the exclusion. No other install step is elevated. A private install journal makes an interrupted owned installation resumable without adopting a namesake Volume or creating a second one.

The shim and login helper run from an installer-owned immutable runtime below `~/Library/Application Support/host-clean/go-boundary-runtime/<implementation-digest>`, never from a checkout or versioned package-manager interpreter. When the implementation, real Go binary, Python path, or installed boundary drifts, a fresh plan reports `status=repair`; its separately approved apply reuses the verified Volume and atomically moves the shim, LaunchAgent, manifest, and Go environment to the new target.

The recorded real Go path is the first `go` entry on `PATH` behind `~/.local/bin` (for example Homebrew's version-independent `/opt/homebrew/bin/go`), not the versioned file it points at, so a package-manager upgrade needs no repair. Only when that entry stops resolving to an executable Go, or is replaced by a different path, does `doctor` report `go_problem real Go binary unavailable` and the shim refuse to run until a repair plan is approved and applied. Manifests written before this binding recorded the versioned path and need one repair to move to the PATH entry. An install journal left below `complete` is reconciled by that same repair: its fingerprint is accepted if it reproduces from the current target or from the toolchain recorded in the committed manifest. A journal that reproduces from neither is rejected (`install journal does not match the current target`) and must be escalated, not hand-edited; never edit the manifest or journal by hand, and never reinstall an old Go to satisfy it. If `doctor` reports drift after a Go change, run `go plan --json` and request approval for the `status=repair` plan.

The installer deliberately preserves legacy `~/Library/Caches/go-build` and `~/go/pkg/mod`. Delete them only after doctor reports `go.status=ok`, raw Go plus shim verification succeeds, and the user separately approves that resolved deletion set.

At quota pressure, the shim releases its shared activity lock, obtains the exclusive recovery lock, verifies that no unmanaged `go` / `compile` / `link` / `cgo` process is active, removes task-owned temporary caches and the shared build cache only, then retries once. It never deletes the shared module cache and never spills back to the Data Volume.

## Cargo Bound Governance

Cargo build cache governance bounds Rust build outputs into the shared DevCache APFS volume while keeping registries, git checkouts, and toolchains unmanaged on host disk.

### Workflow & Commands

1. **Readiness & Install Planning**:
   ```bash
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo plan --project <project-root> [--json]
   ```
   Repeat `--project` for additional roots. The helper selects initial installation or repair, checks the volume, configuration and ownership, and reruns toolchain qualification. Initial installation qualifies every toolchain under `~/.rustup/toolchains` by default, so one toolchain too old for the managed `include` key blocks the whole boundary with `cargo-qualification-include-ignored`; repeat `--toolchain <rustup-name-or-cargo-path>` to enroll only the toolchains you need and leave the rest preserved but unqualified, as repair already does. Pass the same `--toolchain` values to `cargo install`, since they bind the `plan_id`. A repair plan lists selected workspaces to repair, retires `workspace-source-missing` registrations by default (deletes their DevCache outputs and drops ownership metadata), and preserves other historical blocked reasons. With an existing install, a retire-only plan is available even without `--project` when missing-source workspaces remain. Only a successful plan returns an applicable `plan_id`.

2. **Managed Installation**:
   ```bash
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo install --project <project-root> --approve <plan_id>
   ```
   Apply only after the user approves that exact plan. Initial installation incorporates the managed include in `~/.cargo/config.toml` and publishes the immutable runtime and launcher. Repair preserves the global refusal configuration, existing locks, task records for selected workspaces, and volume quota. Missing-source retire deletes those workspaces' DevCache outputs (not restored on rollback) and drops their registration after commit. It briefly closes admission, drains old entry calls, journals ownership replacements, then commits the new active generation. Busy or changed inputs stop the transaction.

   After an interrupted repair, repeat the same `cargo install --approve <plan_id>` to resume the saved transaction. `cargo rollback --approve <plan_id>` restores only an uncommitted repair's unchanged, owned metadata; it preserves external edits and does not make the pre-repair environment healthy. Do not uninstall/reinstall to bypass repair checks. A committed repair requires a fresh plan for further changes.

3. **Managed Rollback & Uninstall**:
   ```bash
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo uninstall --approve <plan_id>
   ```
   In the absence of active tasks, safely rolls back `~/.local/bin/cargo` and restores the original global Cargo configuration without data loss. Rollback verifies the recorded implementation digest, so host-clean source changes made after the install can make it refuse. Deactivation happens first and is not undone: uninstall then reports `status=deactivated` with a `uninstall_retained` line per component and exits non-zero, rather than claiming a clean uninstall. Treat that as incomplete — the launcher symlink and the managed `~/.cargo/config.toml` include are still present and `cargo` will not run until they are reconciled against `cargo-boundary/config-install/journal.json`, whose `plan.before` records the pre-install config digest.

4. **Build-cache GC** (not timed full `cargo clean` on active trees):
   ```bash
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo gc plan --json
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo gc apply --approve <plan_id> --json
   ```
   Plans owned actions: `retire` missing-source registrations (layout/device drift must not mask missing source), `bypass_clean` sibling `debug`/`release`/… under the ownership parent when nested `target/` (or a compatibility symlink to it) is the contract, `idle_clean` cold registered targets (default 14d), `soft_trim` aged `incremental/` on still-active trees (default 7d), and `orphan` unregistered `cargo/targets/*` without a live source. Apply only the exact `plan_id`. Explicit `cargo gc` always includes idle/soft_trim. Default `host-clean plan` / `apply` include a `cargo_gc` section that keeps retire+bypass_clean+orphan always, and adds idle/soft_trim only when DevCache free space is under 16 GiB.

   When helper-owned worktrees are removed, host-clean reclaims **before** delete (`reclaim_before_paths_removed`, also hooked from `wtree remove` / `cleanup-merged`) and **after** (`reclaim_after_paths_removed` + retire-only registration drop). Do not bypass with ad hoc `rm` under DevCache.

   ```bash
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo heal-layout --project <path> --json
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo heal-layout --project <path> --approve <plan_id> --json
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo unregister --project <path> --json
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo unregister --project <path> --approve <plan_id> --json
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo gc schedule plan-install --json
   python3 <host-clean-skill-dir>/scripts/host_clean.py cargo gc schedule install --approve <plan_id> --json
   ```
   `heal-layout` fixes device-only provision layout drift (same inodes). `unregister` drops DevCache registration while the source tree stays. Optional LaunchAgent runs a daily alert plan and applies under free-space pressure with the same-process `plan_id`.

5. **Doctor Verification**:
   ```bash
   python3 <host-clean-skill-dir>/scripts/host_clean.py doctor [--json]
   ```
   Verifies both Go and Cargo boundaries. Cargo workspace readiness uses the same ownership checks as admission. Intact selected workspaces can work while non-missing-source historical registrations remain blocked; `workspace-source-missing` is retired by the next approved repair (including retire-only plans) rather than kept forever. Doctor reports `degraded` until remaining registrations pass. When Cargo Bound is active, doctor also embeds a read-only `cargo.gc` snapshot: registered count/bytes, reclaim action counts and byte estimate, blocked workspaces, layout bypass siblings (`debug`/`release` next to nested `target/`), and largest targets. Run doctor with the bound interpreter (the path recorded in the Cargo launcher / LaunchAgent); a wrong Python prints `cargo-doctor-wrong-interpreter` plus a re-run hint instead of a false `cargo-interpreter-changed` repair signal. Qualification resolves `lsof` via PATH and Darwin `/usr/sbin/lsof` so agent shells that omit `sbin` still work. Source skill, catalog pin, installed skill, and immutable runtime are separate versions: update installed skills through CC Switch Skills Core and the runtime through the approved Cargo installer.

   Local debug target size is dominated by dependency debuginfo. Prefer project
   `[profile.dev] debug = "line-tables-only"`, `[profile.dev.package."*"] debug = false`,
   then re-assert the root package (`[profile.dev.package.<name>] debug = "line-tables-only"`)
   because `package."*"` overrides the top-level profile for every package including the root.
   Rebuild (idle_clean / fresh build) afterward — GC alone cannot shrink live active trees.

### Workspace Admission & Compatibility Links

When native `cargo` is invoked from within a registered workspace, the transparent entry launcher intercepts the call, acquires an activity lock, automatically provisions the dedicated target path on DevCache (`/Volumes/DevCache/cargo/targets/<workspace-id>/target`), and injects `CARGO_TARGET_DIR`. Product tools or Tauri sidecar scripts expecting relative `target/` paths are satisfied through managed compatibility symlinks (`src-tauri/target -> /Volumes/DevCache/.../target`).

`cargo fmt` and `cargo clippy` use the selected toolchain's qualified components,
including `+toolchain` selection and `--manifest-path`. Qualification runs real
format and lint checks before installation; missing or changed components remain
blocked. Clippy accepts lint-level arguments after `--` (for example `-D warnings`);
compiler/output overrides and rustfmt argument passthrough remain unqualified.

## Disposable test runs

`python3 <skill-dir>/scripts/host_clean.py temp run -- <command>` allocates one private
run directory on the existing DevCache, passes `TMPDIR` / `HOST_CLEAN_TEMP_DIR`, and
removes it after the command exits. Python test runners can use the same owner's
`test_workspace.workspace()` context manager. Consumers must put their database,
browser profiles and test files beneath that directory and stop their processes
before leaving it. Export reports explicitly; do not retain test databases.
To reclaim a fixture directory before the run ends, use `remove_idle_directory(path)`;
false means active or uncertain, so preserve it and report the cleanup failure.

Volume identity and the existing 96 GiB quota are checked before use. Encryption is not required.
Less than 1 GiB free, an unavailable volume or an invalid manifest stops the run;
there is no fallback to the system disk and no quota change or new scheduler.
`temp clean` reclaims only helper-created, unlocked directories with no open files.
Active or uncertain runs are preserved, including orphan database/browser processes.
These disposable directories are deleted without backup; session cleanup is unchanged.

## What It Cleans

Git cleanup is part of the default `scan`, `plan`, and `apply` scope below `<home>/Codes`; there is no opt-in switch. It removes only provably helper-owned `wts`/`wtree.py create` worktrees and their recorded local branches. Ordinary branches, manual/imported/switched, detached, name-only lookalikes, remote branches, and dirty, active, unmerged, or uncertain items remain preserved.

- Claude Code raw transcripts under `~/.claude/projects`, excluding subagent transcript files and preserving matching sidecar directories until deletion.
- Codex raw transcripts under `~/.codex/sessions` and `~/.codex/archived_sessions`, excluding subagent sessions.
- Pi raw transcripts under `~/.pi/agent/sessions`, pruning deleted entries from `~/.pi/pi-acp/session-map.json` after backup.
- DeepSeek Harness JSONL session directories under `~/.dsh/sessions` (including `session.jsonl.zstd` when `zstd` is available for safe metadata inspection).
- Gemini CLI, Grok Build, OpenCode, OpenClaw, and Hermes provider-native history using the same discovery and deletion shapes as CC Switch.
- CodeG chat-session artifacts and eligible historical conversations under `--codeg-data-dir`, then `CODEG_DATA_DIR`, falling back to `~/Library/Application Support/codeg`.
- Cursor ACP sessions, workspace storage, logs, and cache. ACP sessions remain inventory-only until reliable per-session active detection exists; eligible storage, logs, and cache are cleanup candidates.

CC Switch parity comes from cleaning provider-native storage; the helper never writes `~/.cc-switch/cc-switch.db`. OpenClaw deletion is routed through the Gateway `sessions.delete` RPC with the planned session ID as a conditional guard, so the provider owns index/transcript lifecycle; a missing CLI, unavailable Gateway, stale identity, or unconfirmed response fails closed. OpenCode and Hermes SQLite mutations use provider-native row semantics after an online backup. CodeG conversations are deleted only through CodeG's loopback API after backing up `codeg.db`; missing credentials, an unavailable service, authentication failure, or an incompatible schema blocks CodeG mutation without direct SQL fallback.

When CodeG is launched with `CODEG_TOKEN` or `CODEG_PORT`, pass the same environment to the helper. Non-empty runtime overrides take precedence over persisted `app_metadata`; secrets are never written to cleanup output.

## Git Worktree Cleanup

The helper is resolved from a bundled `git-worktree-submodule/scripts/wtree.py` (legacy layout), then the user's installed `~/.cursor/skills/git-worktree-submodule/scripts/wtree.py` entry. Installed symlinks resolve to their source checkout. Neither the current working directory nor `--home` selects executable code; a missing helper preserves repositories with `git-helper-unavailable`.

Git discovery is recursive, does not follow directory symlinks, and deduplicates linked worktrees by Git common directory. A checked-out submodule whose superproject is discovered in the same run is reported as a preserved `repository-submodule` entry and never receives an independent cleanup call. `scan` and `plan` use read-only `managed-status --json`; only `apply` calls `cleanup-merged --json` once per repository with planned targets. Empty target lists preserve the read-only inventory without a remote fetch. Apply binds each cleanup call to the planned common directory and exact `(item_type, path, branch, head)` target set. Under the repository lock, `wtree.py` refuses repository identity drift as `repo-identity-changed` and any added, removed, or changed target as `repo-plan-mismatch` before fetch or deletion. `wtree.py` owns registry validation, fresh exact `origin/main` fetch, per-candidate active detection, revalidation, non-force worktree removal, `git branch -d`, lifecycle, and reason codes. Do not reproduce Git eligibility or deletion judgments in prose or ad hoc commands.

Automatic cleanup never uses force, never deletes remote branches, and never archives Git objects. It lists every cleaned, preserved, and failed Git target with its reason. Session/database backup validation completes before Git mutation: backup failure suppresses Git cleanup; a Git failure makes apply incomplete and skips backup retention. Git-only candidates still run when there are no session candidates.

## Safety Policy

The helper preserves:

- session IDs visible in running process arguments, such as `--resume`, `--session-id`, `claude --resume`, or `codex resume`;
- active, open, pinned, running, parent-linked, or uncertain CodeG conversations and their provider-native sessions;
- sessions active within the recent window (`--keep-recent-hours`, default 7 days); Codex and Cursor fallback windows also default to 7 days;
- Claude/Codex transcripts whose session metadata cannot be parsed;
- Cursor ACP session directories, because current Cursor processes do not expose a reliable per-session active ID;
- all other items whose status cannot be classified safely.

If process or CodeG active-state detection is unavailable, the helper must report `uncertainty_reasons` and preserve affected raw sessions instead of guessing that they are inactive. In particular, CodeG chat-session directories are preserved when the helper cannot read the live chat-folder paths needed to distinguish bound directories from orphans.

If CodeG conversation-reference metadata is unreadable or schema-incompatible, every provider-native session type that CodeG can reference is preserved with `codeg-reference-state-uncertain`, and those provider results are non-authoritative. Missing CodeG storage and a valid empty database remain authoritative empty states.

Deletion always writes a manifest and tar.gz backup first, plus online SQLite backups for selected database-backed providers. The backup directory is mode `0700`; private artifacts are mode `0600`. If any required backup fails, deletion does not proceed. A provider failure stops later mutations for that provider, is recorded in `failures`, and skips backup retention. Post-apply counts come from a fresh full-scope scan; if that scan fails, `post_cleanup_scan` is `null`, the failure is recorded, and no deletion is verified. Successful apply retains only the latest complete helper-owned backup; incomplete or unknown directories are never pruned.

Write-time Volume creation, Keychain writes, and `go env` changes require the exact `go plan` approval gate above. Do not add a second scheduler. Do not treat leftover `pin.json` as policy.

## Workflow

1. Run the deterministic self-test after changing the skill or helper:

   ```bash
   python3 <skill-dir>/scripts/host_clean.py self-test
   ```

2. Diagnose bounds first when the question is disk pressure:

   ```bash
   python3 <skill-dir>/scripts/host_clean.py doctor --json
   ```

3. If Go Bound is missing, generate `go plan --json`. Stop before `go apply` until the exact plan is approved.

4. After an approved Go apply, rerun doctor and verify both the raw real Go binary and the installed `go` shim resolve all three caches to the guard paths. Legacy cache deletion remains a separate gate.

5. Scan reclaim candidates:

   ```bash
   python3 <skill-dir>/scripts/host_clean.py scan --json
   ```

   Set `CODEG_DATA_DIR` or pass `--codeg-data-dir` when CodeG stores its data outside the fallback directory.

6. Produce the default full-scope dry-run plan and inspect the item lists:

   ```bash
   python3 <skill-dir>/scripts/host_clean.py plan --items --json
   ```

7. Apply only after the plan matches the user's intent:

   ```bash
   python3 <skill-dir>/scripts/host_clean.py apply --items --json
   ```

8. Verify after apply:

   ```bash
   python3 <skill-dir>/scripts/host_clean.py scan --json
   ```

## Review Checklist Before `apply`

- Active IDs list is non-empty or the user is clearly cleaning a machine with no running agent sessions.
- The default 7-day recent and provider fallback windows are acceptable for the task.
- Delete count is plausible for the user's requested scope.
- The plan path is under the user's home directory, not a shared or system path.
- The backup destination has enough space for the selected delete set.

## Output Expectations

Report the high-signal numbers only:

- scanned count by provider/type;
- kept count and keep-reason summary;
- delete candidate count by provider/type;
- backup directory and manifest path;
- backup retention result;
- failure count, if any;
- post-cleanup scan count.
- Git cleaned/preserved/failed counts and reason summary.
- Doctor bound status and cargo-escape sizes, when doctor was requested.
- Go plan ID, exact APFS target, quota/reserve, and preserved legacy cache paths when planning Bound.
