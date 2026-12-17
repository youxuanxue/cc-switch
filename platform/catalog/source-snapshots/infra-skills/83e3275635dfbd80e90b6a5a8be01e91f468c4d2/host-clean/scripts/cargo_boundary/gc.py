"""Cargo build-cache GC owned by host-clean.

Lifecycle (not ad hoc rm):
- retire: missing-source registrations → delete DevCache outputs + drop ownership
- idle_clean: registered source still present but target cold → empty target/
- soft_trim: active workspaces → drop aged incremental/ dirs only
- bypass_clean: sibling debug/release under ownership parent while nested target/
  (or a compatibility symlink to it) is the contract — unreachable by cargo clean
- orphan: unregistered cargo/targets entries without valid workspace.json

Worktree removal calls ``reclaim_before_paths_removed`` (while paths exist) then
``reclaim_after_paths_removed`` so targets leave with the tree.
"""

from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path
import shutil
import time
from typing import Any

import json
import subprocess

from .artifact import payload_digest
from .loader import load_installation, read_state
from .orchestration import apply_install_plan, build_install_plan
from .runtime import reclaim_workspace
from .state import BoundaryError, WorkspaceState, verify_workspace_source
from .targets import TargetStore
from go_boundary.manifest import ManifestError

DEFAULT_IDLE_DAYS = 14
DEFAULT_SOFT_TRIM_DAYS = 7
# Default host-clean plan/apply only idle/soft_trim when DevCache free falls below this.
DEFAULT_PRESSURE_FREE_BYTES = 16 * 1024**3
# Build dirs that belong under ``…/target/``, not as siblings of it.
_SIBLING_BUILD_NAMES = ("debug", "release", "tmp", "doc", "package")
_INCOMPLETE_STATUSES = frozenset({
    "busy",
    "unfinished-task",
    "pending-retire",
    "reclaimed-registration-deferred",
    "failed",
})
_RETIRE_SOFT_ERRORS = (
    BoundaryError,
    ManifestError,
    OSError,
    ValueError,
    KeyError,
    TypeError,
    subprocess.SubprocessError,
)


def mount_free_bytes(mount: Path) -> int | None:
    try:
        return shutil.disk_usage(mount).free
    except OSError:
        return None


def pressure_includes_idle(mount: Path | None, *, free_bytes: int | None = None,
                           threshold: int = DEFAULT_PRESSURE_FREE_BYTES) -> bool:
    """True when idle_clean/soft_trim should run in the default session GC path."""
    if free_bytes is None and mount is not None:
        free_bytes = mount_free_bytes(mount)
    if free_bytes is None:
        return False
    return free_bytes < threshold


def _mtime_tree(path: Path) -> float | None:
    if not path.exists():
        return None
    newest = path.stat().st_mtime
    for root, dirs, files in os.walk(path, followlinks=False):
        for name in (*dirs, *files):
            try:
                newest = max(newest, (Path(root) / name).stat().st_mtime)
            except OSError:
                continue
    return newest


def _dir_bytes(path: Path) -> int:
    total = 0
    if not path.exists():
        return 0
    for root, _dirs, files in os.walk(path, followlinks=False):
        for name in files:
            try:
                total += (Path(root) / name).stat().st_size
            except OSError:
                continue
    return total


def _sibling_build_dirs(output: Path) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for name in _SIBLING_BUILD_NAMES:
        path = output / name
        if path.is_dir():
            rows.append({"name": name, "path": str(path), "bytes": _dir_bytes(path)})
    return rows


def _source_expects_nested_target(identity: dict) -> bool:
    """True when ``workspace/target`` is a symlink whose link text names ``…/target``."""
    link = Path(identity["workspace"]) / "target"
    if not link.is_symlink():
        return False
    try:
        text = os.readlink(link)
    except OSError:
        return False
    return Path(text).name == "target"


def layout_bypass_for_output(identity: dict, output: Path) -> dict[str, Any] | None:
    """Detect sibling build artifacts that managed nested ``target/`` cannot see.

    Pure flat layout (no nested target, no nested symlink) stays idle_clean's job.
    Mixed or dangling-symlink leftovers are always reclaimable via bypass_clean.
    """
    siblings = _sibling_build_dirs(output)
    if not siblings:
        return None
    nested = output / "target"
    expects_nested = nested.is_dir() or _source_expects_nested_target(identity)
    if not expects_nested:
        return None
    return {
        "workspace_id": identity.get("workspace_id"),
        "workspace": identity.get("workspace"),
        "output": str(output),
        "has_nested_target": nested.is_dir(),
        "expects_nested_target": True,
        "artifacts": siblings,
        "bytes": sum(row["bytes"] for row in siblings),
    }


def scan_layout_bypass(mount: Path, installed: dict) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for key, entry in sorted(installed.get("workspaces", {}).items()):
        identity = entry["identity"]
        found = layout_bypass_for_output(identity, mount / "cargo" / "targets" / key)
        if found is not None:
            rows.append(found)
    rows.sort(key=lambda row: row["bytes"], reverse=True)
    return rows


def _path_covers_workspace(removed: Path, workspace: Path) -> bool:
    try:
        removed = removed.resolve()
    except OSError:
        removed = removed.absolute()
    try:
        workspace = workspace.resolve()
    except OSError:
        workspace = workspace.absolute()
    try:
        workspace.relative_to(removed)
        return True
    except ValueError:
        return removed == workspace


def _matching_workspaces(installed: dict, paths: list[Path]) -> list[tuple[str, dict]]:
    unique: list[tuple[str, dict]] = []
    for key, entry in installed["workspaces"].items():
        identity = entry["identity"]
        workspace = Path(identity["workspace"])
        if any(_path_covers_workspace(path, workspace) for path in paths):
            unique.append((key, identity))
    return unique


@dataclass(frozen=True)
class GcPlan:
    home: Path
    payload_json: str

    @property
    def data(self) -> dict:
        return json.loads(self.payload_json)

    @property
    def plan_id(self) -> str:
        return payload_digest(self.data)

    def payload(self) -> dict:
        d = self.data
        return {
            "plan_kind": "cargo-gc",
            "plan_id": self.plan_id,
            "idle_days": d["idle_days"],
            "soft_trim_days": d["soft_trim_days"],
            "include_idle_trim": d.get("include_idle_trim", True),
            "actions": list(d["actions"]),
            "effects": list(d["effects"]),
            "bytes_estimate": d["bytes_estimate"],
        }


def build_gc_plan(
    home: Path,
    *,
    idle_days: int = DEFAULT_IDLE_DAYS,
    soft_trim_days: int = DEFAULT_SOFT_TRIM_DAYS,
    include_idle_trim: bool = True,
    now: float | None = None,
) -> GcPlan:
    """Read-only GC plan. Empty actions still yield a stable plan_id.

    ``include_idle_trim=False`` keeps retire + orphan only (default session path
    when DevCache is not under free-space pressure). Explicit ``cargo gc`` keeps
    the full idle/soft_trim defaults.
    """
    home = home.expanduser().resolve(strict=True)
    now = time.time() if now is None else now
    idle_cut = now - idle_days * 86400
    soft_cut = now - soft_trim_days * 86400
    actions: list[dict[str, Any]] = []
    bytes_estimate = 0
    effects = [
        "retire-missing-source-workspaces",
        "reclaim-layout-bypass-siblings",
        "delete-unregistered-orphan-targets",
    ]
    if include_idle_trim:
        effects[1:1] = [
            "idle-clean-cold-targets",
            "soft-trim-aged-incremental",
        ]

    try:
        policy, installed = load_installation(home)
    except (OSError, BoundaryError, ValueError, KeyError, TypeError):
        data = {
            "schema": 1,
            "kind": "cargo-gc",
            "home": str(home),
            "idle_days": idle_days,
            "soft_trim_days": soft_trim_days,
            "include_idle_trim": include_idle_trim,
            "actions": [],
            "effects": effects,
            "bytes_estimate": 0,
            "cargo_status": "not-installed-or-unavailable",
        }
        return GcPlan(home, json.dumps(data, sort_keys=True, ensure_ascii=True))

    mount = policy.mount
    registered = set(installed["workspaces"])

    for key, entry in sorted(installed["workspaces"].items()):
        identity = entry["identity"]
        workspace = Path(identity["workspace"])
        output = mount / "cargo" / "targets" / key
        target = output / "target"
        size = _dir_bytes(output)
        try:
            verify_workspace_source(identity)
            source_missing = False
        except BoundaryError as exc:
            if str(exc) != "workspace-source-missing":
                actions.append({
                    "action": "preserve",
                    "workspace_id": key,
                    "workspace": str(workspace),
                    "reason": str(exc),
                    "bytes": size,
                })
                continue
            source_missing = True
        if source_missing:
            actions.append({
                "action": "retire",
                "workspace_id": key,
                "workspace": str(workspace),
                "reason": "workspace-source-missing",
                "bytes": size,
            })
            bytes_estimate += size
            continue
        bypass = layout_bypass_for_output(identity, output)
        bypass_bytes = 0
        if bypass is not None and bypass["bytes"] > 0:
            bypass_bytes = int(bypass["bytes"])
            actions.append({
                "action": "bypass_clean",
                "workspace_id": key,
                "workspace": str(workspace),
                "reason": "sibling-build-outside-nested-target",
                "bytes": bypass_bytes,
                "artifacts": [row["name"] for row in bypass["artifacts"]],
            })
            bytes_estimate += bypass_bytes
        if not include_idle_trim:
            continue
        build_root = target if target.is_dir() else output
        mtime = _mtime_tree(build_root)
        has_build = target.is_dir() or any(
            (output / name).is_dir() for name in ("debug", "release")
        )
        if mtime is not None and mtime < idle_cut and has_build:
            # idle_clean with nested target/ only removes target/; siblings are
            # already counted under bypass_clean — do not double-count.
            idle_bytes = _dir_bytes(target) if target.is_dir() else max(0, size - bypass_bytes)
            actions.append({
                "action": "idle_clean",
                "workspace_id": key,
                "workspace": str(workspace),
                "reason": f"target-idle-{idle_days}d",
                "bytes": idle_bytes,
                "mtime": mtime,
            })
            bytes_estimate += idle_bytes
            continue
        # Soft trim only when not idle-cleaning. Prefer nested target/; sibling
        # incremental under bypass artifacts is owned by bypass_clean instead.
        trimmed = 0
        soft_roots = (target,) if target.is_dir() else (output,)
        for profile in ("debug", "release"):
            for root in soft_roots:
                incremental = root / profile / "incremental"
                if not incremental.is_dir():
                    continue
                im = _mtime_tree(incremental)
                if im is not None and im < soft_cut:
                    part = _dir_bytes(incremental)
                    trimmed += part
                    actions.append({
                        "action": "soft_trim",
                        "workspace_id": key,
                        "workspace": str(workspace),
                        "path": str(incremental),
                        "reason": f"incremental-idle-{soft_trim_days}d",
                        "bytes": part,
                        "mtime": im,
                    })
                break
        bytes_estimate += trimmed

    targets_root = mount / "cargo" / "targets"
    if targets_root.is_dir():
        for child in sorted(targets_root.iterdir()):
            if not child.is_dir() or child.name in registered:
                continue
            owner = child / "workspace.json"
            size = _dir_bytes(child)
            if owner.is_file():
                try:
                    meta = read_state(owner)
                    ws = Path(meta.get("workspace", ""))
                    if ws.exists():
                        actions.append({
                            "action": "preserve",
                            "workspace_id": child.name,
                            "workspace": str(ws),
                            "reason": "orphan-has-live-source",
                            "bytes": size,
                        })
                        continue
                except (OSError, ValueError, KeyError, TypeError):
                    pass
            actions.append({
                "action": "orphan",
                "workspace_id": child.name,
                "workspace": None,
                "path": str(child),
                "reason": "unregistered-or-source-missing",
                "bytes": size,
            })
            bytes_estimate += size

    data = {
        "schema": 1,
        "kind": "cargo-gc",
        "home": str(home),
        "mount": str(mount),
        "idle_days": idle_days,
        "soft_trim_days": soft_trim_days,
        "include_idle_trim": include_idle_trim,
        "actions": actions,
        "effects": effects,
        "bytes_estimate": bytes_estimate,
        "cargo_status": "installed",
    }
    return GcPlan(home, json.dumps(data, sort_keys=True, ensure_ascii=True))


def build_session_gc_plan(home: Path, **kwargs: Any) -> GcPlan:
    """Default host-clean plan path: full idle/soft_trim only under free-space pressure."""
    include = kwargs.pop("include_idle_trim", None)
    if include is None:
        try:
            policy, _installed = load_installation(home)
            include = pressure_includes_idle(policy.mount)
        except (OSError, BoundaryError, ValueError, KeyError, TypeError):
            include = False
    return build_gc_plan(home, include_idle_trim=include, **kwargs)


def _idle_clean(policy, identity: dict) -> str:
    store = TargetStore(policy.mount, policy.container_uuid, identity)
    with WorkspaceState(policy.state_root, identity) as owned:
        with owned.activity(exclusive=True, blocking=False):
            if not owned.reconcile():
                return "unfinished-task"
            if not store.parent.exists():
                return "already-empty"
            if (store.parent / "target").exists():
                return "cleaned" if store.remove() else "already-empty"
            # Flat layout: CARGO_TARGET_DIR pointed at the ownership parent.
            with store._open():
                removed_any = False
                for name in _SIBLING_BUILD_NAMES:
                    path = store.parent / name
                    if path.is_dir():
                        shutil.rmtree(path)
                        removed_any = True
                return "cleaned" if removed_any else "already-empty"


def _bypass_clean(policy, identity: dict) -> str:
    """Remove sibling build dirs; leave nested ``target/`` intact."""
    store = TargetStore(policy.mount, policy.container_uuid, identity)
    with WorkspaceState(policy.state_root, identity) as owned:
        with owned.activity(exclusive=True, blocking=False):
            if not owned.reconcile():
                return "unfinished-task"
            if layout_bypass_for_output(identity, store.parent) is None:
                return "already-empty"
            with store._open():
                removed_any = False
                for name in _SIBLING_BUILD_NAMES:
                    path = store.parent / name
                    if path.is_dir():
                        shutil.rmtree(path)
                        removed_any = True
                return "cleaned" if removed_any else "already-empty"


def _soft_trim(policy, identity: dict, incremental: Path) -> str:
    store = TargetStore(policy.mount, policy.container_uuid, identity)
    try:
        incremental.resolve().relative_to(store.parent.resolve())
    except ValueError as exc:
        raise BoundaryError("cargo-gc-trim-outside-target") from exc
    if incremental.name != "incremental":
        raise BoundaryError("cargo-gc-trim-not-incremental")
    with WorkspaceState(policy.state_root, identity) as owned:
        with owned.activity(exclusive=True, blocking=False):
            if not owned.reconcile():
                return "unfinished-task"
            with store._open():
                if not incremental.is_dir():
                    return "already-empty"
                shutil.rmtree(incremental)
            return "trimmed"


def _delete_orphan(path: Path, mount: Path) -> str:
    resolved = path.resolve()
    root = (mount / "cargo" / "targets").resolve()
    try:
        resolved.relative_to(root)
    except ValueError as exc:
        raise BoundaryError("cargo-gc-orphan-outside-targets") from exc
    if not resolved.is_dir():
        return "already-empty"
    if (resolved / "workspace.json").is_file():
        meta = read_state(resolved / "workspace.json")
        ws = Path(meta.get("workspace", ""))
        if ws.exists():
            raise BoundaryError("cargo-gc-orphan-source-appeared")
    shutil.rmtree(resolved)
    return "deleted"


def apply_gc_plan(plan: GcPlan, *, approval: str) -> dict[str, Any]:
    if approval != plan.plan_id:
        raise BoundaryError("cargo-gc-approval-mismatch")
    # Re-resolve; refuse drift.
    fresh = build_gc_plan(
        plan.home,
        idle_days=plan.data["idle_days"],
        soft_trim_days=plan.data["soft_trim_days"],
        include_idle_trim=plan.data.get("include_idle_trim", True),
    )
    if fresh.plan_id != plan.plan_id:
        raise BoundaryError("cargo-gc-plan-changed")

    results: list[dict[str, Any]] = []
    if plan.data.get("cargo_status") != "installed":
        return {"status": "skipped", "plan_id": plan.plan_id, "results": results,
                "reason": plan.data.get("cargo_status")}

    policy, installed = load_installation(plan.home)
    retire_keys = [a["workspace_id"] for a in plan.data["actions"] if a["action"] == "retire"]

    for action in plan.data["actions"]:
        kind = action["action"]
        if kind == "preserve":
            results.append({**action, "status": "preserved"})
            continue
        try:
            if kind == "idle_clean":
                identity = installed["workspaces"][action["workspace_id"]]["identity"]
                status = _idle_clean(policy, identity)
                results.append({**action, "status": status})
            elif kind == "bypass_clean":
                identity = installed["workspaces"][action["workspace_id"]]["identity"]
                status = _bypass_clean(policy, identity)
                results.append({**action, "status": status})
            elif kind == "soft_trim":
                identity = installed["workspaces"][action["workspace_id"]]["identity"]
                status = _soft_trim(policy, identity, Path(action["path"]))
                results.append({**action, "status": status})
            elif kind == "orphan":
                status = _delete_orphan(Path(action["path"]), policy.mount)
                results.append({**action, "status": status})
            elif kind == "retire":
                # Handled in batch via repair retire-only below.
                results.append({**action, "status": "pending-retire"})
            else:
                results.append({**action, "status": "unknown-action"})
        except BlockingIOError:
            results.append({**action, "status": "busy"})
        except BoundaryError as exc:
            results.append({**action, "status": "failed", "error": str(exc)})
        except OSError as exc:
            results.append({**action, "status": "failed", "error": f"os-error:{exc}"})

    retire_result = None
    if retire_keys:
        # First reclaim outputs for missing sources (works even when repair is blocked).
        for key in retire_keys:
            entry = installed["workspaces"].get(key)
            if not entry:
                continue
            identity = entry["identity"]
            store = TargetStore(policy.mount, policy.container_uuid, identity)
            try:
                with WorkspaceState(policy.state_root, identity) as owned:
                    status = reclaim_workspace(owned, store)
                results.append({
                    "action": "reclaim",
                    "workspace_id": key,
                    "workspace": identity["workspace"],
                    "status": status,
                })
            except BoundaryError as exc:
                results.append({
                    "action": "reclaim",
                    "workspace_id": key,
                    "status": "failed",
                    "error": str(exc),
                })
        try:
            repair_plan = build_install_plan(plan.home, [])
            if repair_plan.data.get("retired"):
                retire_result = apply_install_plan(repair_plan, approval=repair_plan.plan_id)
                for row in results:
                    if row.get("status") == "pending-retire":
                        row["status"] = "retired"
            else:
                for row in results:
                    if row.get("status") == "pending-retire":
                        row["status"] = "reclaimed-registration-deferred"
        except _RETIRE_SOFT_ERRORS as exc:
            retire_result = {"status": "deferred", "error": str(exc)}
            for row in results:
                if row.get("status") == "pending-retire":
                    row["status"] = "reclaimed-registration-deferred"
                    row["error"] = str(exc)

    failed = [r for r in results if r.get("status") == "failed"]
    incomplete = [r for r in results if r.get("status") in _INCOMPLETE_STATUSES]
    if failed:
        status = "failed"
    elif incomplete:
        status = "incomplete"
    else:
        status = "applied"
    return {
        "status": status,
        "plan_id": plan.plan_id,
        "results": results,
        "retire": retire_result,
    }


def reclaim_before_paths_removed(home: Path, paths: list[str | Path]) -> dict[str, Any]:
    """Sync hook before helper-owned worktrees are deleted.

    Empties owned DevCache targets while the source path still exists (stable
    identity/locks). Registration drop waits for ``reclaim_after_paths_removed``.
    """
    home = home.expanduser().resolve(strict=True)
    pending = [Path(p) for p in paths if p]
    if not pending:
        return {"status": "noop", "results": []}
    try:
        policy, installed = load_installation(home)
    except (OSError, BoundaryError, ValueError, KeyError, TypeError):
        return {"status": "cargo-unavailable", "results": []}

    unique = _matching_workspaces(installed, pending)
    results: list[dict[str, Any]] = []
    for key, identity in unique:
        try:
            status = _idle_clean(policy, identity)
            results.append({
                "workspace_id": key,
                "workspace": identity["workspace"],
                "status": status,
                "phase": "before-remove",
            })
        except BoundaryError as exc:
            results.append({
                "workspace_id": key,
                "workspace": identity["workspace"],
                "status": "failed",
                "error": str(exc),
                "phase": "before-remove",
            })
        except BlockingIOError:
            results.append({
                "workspace_id": key,
                "workspace": identity["workspace"],
                "status": "busy",
                "phase": "before-remove",
            })

    failed = [r for r in results if r.get("status") in {"failed", "busy", "unfinished-task"}]
    return {
        "status": "incomplete" if failed else ("applied" if results else "noop"),
        "results": results,
    }


def reclaim_after_paths_removed(home: Path, paths: list[str | Path]) -> dict[str, Any]:
    """Sync hook after helper-owned worktrees are deleted.

    Deletes owned DevCache outputs for matching registrations, then attempts
    retire-only repair to drop ownership metadata.
    """
    home = home.expanduser().resolve(strict=True)
    removed = [Path(p) for p in paths if p]
    if not removed:
        return {"status": "noop", "results": []}
    try:
        policy, installed = load_installation(home)
    except (OSError, BoundaryError, ValueError, KeyError, TypeError):
        return {"status": "cargo-unavailable", "results": []}

    unique = _matching_workspaces(installed, removed)

    results: list[dict[str, Any]] = []
    for key, identity in unique:
        store = TargetStore(policy.mount, policy.container_uuid, identity)
        try:
            with WorkspaceState(policy.state_root, identity) as owned:
                status = reclaim_workspace(owned, store)
            results.append({
                "workspace_id": key,
                "workspace": identity["workspace"],
                "status": status,
            })
        except BoundaryError as exc:
            results.append({
                "workspace_id": key,
                "workspace": identity["workspace"],
                "status": "failed",
                "error": str(exc),
            })
        except BlockingIOError:
            results.append({
                "workspace_id": key,
                "workspace": identity["workspace"],
                "status": "busy",
            })

    retire = None
    if unique:
        try:
            repair_plan = build_install_plan(home, [])
            if repair_plan.data.get("retired"):
                retire = apply_install_plan(repair_plan, approval=repair_plan.plan_id)
            else:
                retire = {"status": "no-retire-candidates"}
        except _RETIRE_SOFT_ERRORS as exc:
            # Outputs already reclaimed; registration drop can wait for cargo repair.
            retire = {"status": "deferred", "error": str(exc)}

    failed = [r for r in results if r.get("status") in {"failed", "busy"}]
    return {
        "status": "incomplete" if failed else ("applied" if results else "noop"),
        "results": results,
        "retire": retire,
    }


def scan_gc_summary(home: Path, **kwargs: Any) -> dict[str, Any]:
    """Compact summary for host-clean plan/apply JSON."""
    plan = build_gc_plan(home, **kwargs)
    d = plan.payload()
    by_action: dict[str, int] = {}
    for action in d["actions"]:
        if action["action"] == "preserve":
            continue
        by_action[action["action"]] = by_action.get(action["action"], 0) + 1
    return {
        "plan_id": d["plan_id"],
        "bytes_estimate": d["bytes_estimate"],
        "action_counts": by_action,
        "action_count": sum(by_action.values()),
        "idle_days": d["idle_days"],
        "soft_trim_days": d["soft_trim_days"],
        "include_idle_trim": d.get("include_idle_trim", True),
        "apply_available": sum(by_action.values()) > 0,
    }
