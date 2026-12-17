"""Narrow administrator boundary for Time Machine volume exclusion."""

from __future__ import annotations

import subprocess
from typing import Callable

from .probe import probe_time_machine_excluded, probe_volume


Run = Callable[..., subprocess.CompletedProcess]
ExclusionProbe = Callable[[str], bool]
VolumeProbe = Callable[[str], dict[str, object]]

_ADMIN_SCRIPT = (
    "on run argv",
    'if (count of argv) is not 1 then error "expected one volume path"',
    "set targetPath to item 1 of argv",
    'do shell script ("/usr/bin/tmutil addexclusion -v " & quoted form of targetPath) '
    "with administrator privileges",
    "end run",
)


class TimeMachineError(RuntimeError):
    pass


def _output_text(value: str | bytes | None) -> str:
    if isinstance(value, bytes):
        return value.decode(errors="replace").strip()
    return str(value or "").strip()


def ensure_volume_excluded(
    path: str,
    *,
    volume_uuid: str,
    run: Run = subprocess.run,
    exclusion_probe: ExclusionProbe | None = None,
    volume_probe: VolumeProbe | None = None,
) -> bool:
    """Ensure one APFS volume is excluded, returning whether authorization ran."""
    excluded = exclusion_probe or (
        lambda target: probe_time_machine_excluded(target, run=run)
    )
    observe = volume_probe or (lambda reference: probe_volume(reference, run=run))

    def verify_target() -> None:
        volume = observe(volume_uuid)
        expected = {
            "volume_uuid": volume_uuid,
            "encrypted": True,
            "locked": False,
            "mounted": True,
            "mount_path": path,
        }
        if any(volume.get(key) != value for key, value in expected.items()):
            raise TimeMachineError(
                "Time Machine authorization target no longer matches the approved Volume"
            )

    verify_target()
    if excluded(path):
        return False

    args = ["/usr/bin/osascript"]
    for statement in _ADMIN_SCRIPT:
        args.extend(("-e", statement))
    args.append(path)
    completed = run(
        args,
        capture_output=True,
        check=False,
        text=True,
    )
    if completed.returncode != 0:
        detail = _output_text(completed.stderr) or "authorization was denied"
        raise TimeMachineError(
            f"administrator authorization for Time Machine exclusion failed: {detail}"
        )
    verify_target()
    if not excluded(path):
        raise TimeMachineError(
            "Time Machine still includes the DevCache volume after authorization"
        )
    return True
