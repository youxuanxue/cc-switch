"""Task lifecycle for reviewed non-detaching owner adapters, not arbitrary CLI exec.

There is deliberately no public `run <shell command>` endpoint. The installer,
transparent Cargo dispatcher and product adapters must be qualified separately.
"""

from __future__ import annotations

import os
from pathlib import Path
import signal
import subprocess
import threading
import time
from typing import Callable

from .state import BoundaryError, WorkspaceState, verify_workspace_source
from .targets import TargetStore


OUTPUT_VARIABLES = ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")


def group_alive(group: int) -> bool:
    try:
        os.killpg(group, 0)
        return True
    except ProcessLookupError:
        return False


def _forward(group: int, number: int) -> None:
    try:
        os.killpg(group, number)
    except ProcessLookupError:
        pass


def run_task(
    state: WorkspaceState,
    store: TargetStore,
    command: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    after_success: Callable[[Path], None] | None = None,
    settle_timeout: float = 10.0,
    before_start: Callable[[], None] | None = None,
    exclusive: bool = False,
) -> int:
    """Supervise an owner-qualified non-detaching adapter, including sync copy.

    after_success must be synchronous and must not launch background consumers.
    Unknown completion preserves the record even if the process group lost FDs.
    """
    if state.identity != store.identity:
        raise BoundaryError("task-target-identity-mismatch")
    if threading.current_thread() is not threading.main_thread():
        raise BoundaryError("task-supervisor-requires-main-thread")
    if not command or settle_timeout <= 0:
        raise BoundaryError("invalid-task-command")
    if any(name in env for name in OUTPUT_VARIABLES) or "HOST_CLEAN_CARGO_TASK" in env:
        raise BoundaryError("caller-output-override-or-nested-task")
    with state.activity(exclusive=exclusive, blocking=not exclusive) as descriptor:
        verify_workspace_source(state.identity)
        # The policy may have changed while this invocation waited for its lock.
        # Check before *any* task/output mutation, including clean reconciliation.
        if before_start is not None:
            before_start()
        if exclusive and not state.reconcile():
            raise BoundaryError("unfinished-task")
        record = state.start()
        child = None
        settled = False
        cancelled: list[int] = []
        previous = {}
        try:
            for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
                previous[number] = signal.signal(number, lambda number, _frame: cancelled.append(number))
            target = store.prepare()
            if before_start is not None:
                before_start()
            task_env = dict(env, CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target),
                            HOST_CLEAN_CARGO_TASK=record["task"],
                            HOST_CLEAN_CARGO_LEASE_FD=str(descriptor))
            if cancelled:
                return 128 + cancelled[0]
            child = subprocess.Popen(command, cwd=cwd, env=task_env,
                                     pass_fds=(descriptor,), start_new_session=True)
            forwarded = 0
            deadline = None
            while True:
                code = child.poll()
                while forwarded < len(cancelled):
                    _forward(child.pid, cancelled[forwarded])
                    forwarded += 1
                    if deadline is None:
                        deadline = time.monotonic() + settle_timeout
                if code is not None:
                    if not group_alive(child.pid):
                        settled = True
                        break
                    if deadline is None:
                        deadline = time.monotonic() + settle_timeout
                if deadline is not None and time.monotonic() >= deadline:
                    raise BoundaryError("task-completion-uncertain")
                time.sleep(0.02)
            code = 128 + cancelled[0] if cancelled else (128 - code if code < 0 else code)
            if code == 0 and after_success is not None:
                after_success(target)
            return 128 + cancelled[0] if cancelled else code
        finally:
            try:
                if settled or child is None:
                    state.retire(record)
            finally:
                for number, handler in previous.items():
                    signal.signal(number, handler)


def reclaim_workspace(state: WorkspaceState, store: TargetStore) -> str:
    """Only the host-clean lifecycle owner calls this after installation gates.

    `workspace-source-missing` defaults to reclaim: delete owned outputs. Other
    source failures stay fail-closed. Registration retirement is repair's job.
    """
    if state.identity != store.identity:
        raise BoundaryError("task-target-identity-mismatch")
    try:
        with state.activity(exclusive=True, blocking=False):
            missing_source = False
            try:
                verify_workspace_source(state.identity)
            except BoundaryError as exc:
                if str(exc) != "workspace-source-missing":
                    raise
                missing_source = True
            # A stale volume must not even retire task records before refusal.
            if store.parent.exists():
                with store._open():
                    pass
            elif not missing_source:
                with store._open():
                    pass
            if not state.reconcile():
                return "unfinished-task"
            removed = False
            if store.parent.exists():
                if (store.parent / "target").exists():
                    removed = store.remove()
                if missing_source:
                    # Drop the owned parent once target/ is gone; metadata is tiny
                    # but must not keep a source-less workspace on DevCache.
                    for name in sorted(store.parent.iterdir(), key=lambda p: p.name, reverse=True):
                        if name.is_dir():
                            name.rmdir()
                        else:
                            name.unlink()
                    store.parent.rmdir()
                    removed = True
            return "reclaimed" if removed else "already-empty"
    except BlockingIOError:
        return "busy"
