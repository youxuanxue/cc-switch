---
name: git-worktree-submodule
description: >-
  Use when an agent must manage shared-submodule Git worktrees in a chat session, or an operator
  needs the human wts versus agent wtree.py boundary.
---

# Git Worktree Submodule

**Audience split:** humans run **`wts`** (see Human CLI below). **Agents** load this skill and call **`wtree.py`** — never hand-roll `git worktree add`, `git switch`, or `git submodule update --init` on submodule repos.

Resolve the helper once per agent session:

```bash
WTREE="$(python3 git-worktree-submodule/scripts/wtree.py script-path)"
```

## Human CLI (not for agents)

Humans create an isolated worktree and start an interactive session with **`wts`** (`dev-rules/global/bin/wts` → `~/.local/bin/wts` via `sync.sh`):

```bash
cd ~/Codes/<repo>
wts <slug>                     # default: exec agent --workspace <worktree> in this terminal
wts <slug> codex|claude|gemini|kimi|grok|dsh|pi # other CLIs
wts open <slug>         # existing worktree
wts --help              # full usage
```

**Cursor Agent CLI vs Codex:** `wts` exec's `agent --workspace <abs-worktree>` after `cd` into the worktree. Codex `-C` retargets the whole session the same way. Without `agent shell-integration`, bare `agent` is the real CLI binary — use `wts` or `agent --workspace /abs/path/to/worktree --trust` for worktree isolation.

Do not route human requests through this skill when `wts` suffices.

## Agent workflow

1. `status --json` when worktrees may already exist.
2. **`create --no-open-workspace --json <slug>`** for isolation (base **`origin/main`**, path `../<repo>-wt-<slug>`, branch `chore/<slug>`). Use `add` / `switch` only when a specific path or branch is required.
3. Read **`session_switch`** from JSON and bind on the **next** tool call:
   - `workdir` / `session-workdir` — canonical worktree root
   - `tool_call.shell_param` + `tool_call.shell_value` — set on the next shell call
   - `file_tools` — path policy for file tools after switch
   - `verify.command` — run via shell with the same shell parameter
4. Run **`session-check`** before any file edit, test, or relative-path read.
5. Do **not** keep editing the main checkout after switch (`agent_directive.do_not_continue_in_main_worktree`).
6. **`repair-submodules`** before editing submodule files if the worktree was created outside this helper.
7. **`remove --force`** only when the user explicitly requests cleanup.

Writes `wtree-session.json` inside the worktree's own Git dir (`git rev-parse --git-dir`) as the binding record, never in the worktree root. On the next `add` / `create` / `switch`, the helper removes a legacy root `.wtree-session.json` only when it is valid helper-owned state whose `workdir` matches exactly; unknown or mismatched files are preserved.

## Platform Matrix

| Platform | Shell tool | Shell parameter | File tools after switch |
| --- | --- | --- | --- |
| **Codex** | `shell` / exec | `workdir` | Prefer absolute paths under `workdir` |
| **Claude Code** | `Bash` | `cwd` | Set `cwd` on Bash and Read/Edit/Grep when available |
| **Cursor Agent** | `Shell` | `working_directory` | **Absolute** paths under `session-workdir` — workspace root does not move |
| **Plain shell** | shell | `cd` | Absolute paths when cwd is not persistent |

Always pass `--json` on `create` / `add` / `switch`. Do not guess parameter names from prose.

## Commands (agents)

Run from inside the repo or pass `--repo <path>`. Prefer **`--no-open-workspace`** (agents must not open Cursor IDE by default).

```bash
python3 "$WTREE" status --repo . --json
python3 "$WTREE" create --repo . --no-open-workspace --json <slug>
python3 "$WTREE" switch --repo . --branch chore/<slug> --json
python3 "$WTREE" repair-submodules --worktree ../<repo>-wt-<slug>
python3 "$WTREE" session-check --expected /absolute/path/to/worktree
python3 "$WTREE" remove --repo . --path ../<repo>-wt-<slug> --force
```

Lower-level `add`, `open-workspace`, and escape hatches (`--base`, `--reuse-branch`) remain in `wtree.py --help`.

## Managed Cleanup Provider Contract

`host-clean` (owned by [infra-skills](https://github.com/youxuanxue/infra-skills), catalogued here) is the sole operator entry point for automatic Git cleanup. It uses `managed-status --json` for read-only scan/plan inventory and `cleanup-merged --json` once per repository during apply. Do not use `cleanup-merged` for ad hoc target selection. The apply call carries hidden orchestration bindings for the planned Git common directory and exact `(item_type, path, branch, head)` target set; these are intentionally suppressed from public help.

`wtree.py` records creation ownership in durable `<git-common-dir>/wtree-managed.json`. A valid current `source=create` record is migration evidence for pre-registry worktrees; removal changes the entry to `worktree-removed`, and successful branch deletion retires it. The registry, not a name pattern, proves ownership through branch retirement.

Only a registered helper-owned worktree and its recorded local branch can be candidates. Under the repository lock and before fetch or deletion, `wtree.py` re-resolves the common directory and managed inventory. Repository identity drift is `repo-identity-changed`; any added, removed, or changed planned target is `repo-plan-mismatch`. It then fetches exact `origin/main`, revalidates ownership, clean/active/merged state, refreshes active-process detection immediately before each candidate removal, and removes the worktree without force before attempting `git branch -d`. Automatic cleanup never uses force, never deletes remote branches, and never archives Git objects. Manual, imported, switched, detached, name-only, dirty, active, unmerged, or uncertain targets remain preserved with reason codes. Checked-out Git submodules are visible as preserved `repository-submodule` repositories and are not independently mutated when their superproject is discovered in the same run.

For stale ownership records, run `reconcile-registry --repo <repo> --json` first, then add `--apply` to back up and retire only records whose worktree path, Git registration, and local branch are all absent. Existing branches, paths, registrations, and uncertain filesystem states remain preserved. This command never deletes worktrees or branches; reclamation still belongs to `host-clean`.

## Session switch (per platform)

Follow `session_switch` JSON literally.

**Codex:** set `workdir` on every subsequent shell/exec call.

**Claude Code:** set `cwd` on Bash and file tools. Do **not** use `claude -w/--worktree` or EnterWorktree — wrong submodule layout.

**Cursor Agent:** set `working_directory` on every Shell call; Read/Write/StrReplace/Grep must use **absolute** paths under `session-workdir`. Optional `workspace_switch.recommended_command` (`cursor -n …`) only when the user explicitly wants a new IDE window — default human path is `wts`, not IDE.

**Verify (all):** run `session_switch.verify.command` with the same shell parameter before edits.

## Submodule invariant

Each initialized submodule path is a normal directory backed by the canonical submodule repo's own `git worktree` — not a symlink, not an independent clone under `.git/worktrees/.../modules`. The helper refuses incompatible gitlink SHAs.

## Safety

- No directory symlinks for submodules.
- No plain `git submodule update --init` in a new superproject worktree (run `repair-submodules` if it already happened).
- No `agent -w/--worktree` on submodule repos.
- Stop and surface dirty submodule paths; do not auto-remove.
