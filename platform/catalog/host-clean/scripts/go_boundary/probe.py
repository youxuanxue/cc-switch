"""Read-only macOS APFS probes."""

from __future__ import annotations

import plistlib
import subprocess
from typing import Callable


Run = Callable[..., subprocess.CompletedProcess]


def _run_plist(args: list[str], *, run: Run) -> dict:
    completed = run(args, capture_output=True, check=False)
    if completed.returncode != 0:
        return {}
    data = completed.stdout
    if isinstance(data, str):
        data = data.encode()
    try:
        parsed = plistlib.loads(data)
    except (plistlib.InvalidFileException, ValueError, TypeError):
        return {}
    return parsed if isinstance(parsed, dict) else {}


def parse_volume_info(parsed: dict) -> dict[str, object]:
    mount_path = str(parsed.get("MountPoint") or "").strip()
    return {
        "volume_uuid": str(parsed.get("VolumeUUID") or parsed.get("APFSVolumeUUID") or ""),
        "volume_name": str(parsed.get("VolumeName") or parsed.get("Name") or ""),
        "device_identifier": str(parsed.get("DeviceIdentifier") or ""),
        "container_reference": str(parsed.get("APFSContainerReference") or ""),
        "encrypted": bool(
            parsed.get("Encryption")
            or parsed.get("FileVault")
            or parsed.get("Encrypted")
        ),
        "locked": bool(parsed.get("Locked")),
        "quota_bytes": int(parsed.get("CapacityQuota") or 0),
        "reserve_bytes": int(parsed.get("CapacityReserve") or 0),
        "capacity_in_use": int(parsed.get("CapacityInUse") or 0),
        "capacity_available": int(parsed.get("APFSContainerFree") or parsed.get("FreeSpace") or 0),
        "mounted": bool(mount_path),
        "mount_path": mount_path,
    }


def probe_volume(reference: str, *, run: Run = subprocess.run) -> dict[str, object]:
    parsed = _run_plist(["/usr/sbin/diskutil", "info", "-plist", reference], run=run)
    observed = parse_volume_info(parsed)
    if "CapacityQuota" in parsed and "CapacityReserve" in parsed:
        return observed

    volume_uuid = str(observed.get("volume_uuid") or "")
    matches = [
        volume
        for container in probe_apfs(run=run)["containers"]
        for volume in container.get("volumes") or []
        if volume.get("volume_uuid") == volume_uuid
    ]
    if len(matches) == 1:
        observed["quota_bytes"] = matches[0]["quota_bytes"]
        observed["reserve_bytes"] = matches[0]["reserve_bytes"]
    return observed


def probe_apfs(*, run: Run = subprocess.run) -> dict[str, object]:
    parsed = _run_plist(["/usr/sbin/diskutil", "apfs", "list", "-plist"], run=run)
    containers: list[dict[str, object]] = []
    for raw_container in parsed.get("Containers") or []:
        volumes = []
        for raw_volume in raw_container.get("Volumes") or []:
            volumes.append(parse_volume_info(raw_volume))
        containers.append(
            {
                "container_reference": str(raw_container.get("ContainerReference") or ""),
                "container_uuid": str(raw_container.get("APFSContainerUUID") or ""),
                "capacity_free": int(raw_container.get("CapacityFree") or 0),
                "volumes": volumes,
            }
        )
    return {"containers": containers}


def resolve_data_container(
    *, data_path: str = "/System/Volumes/Data", run: Run = subprocess.run
) -> dict[str, object]:
    info = _run_plist(["/usr/sbin/diskutil", "info", "-plist", data_path], run=run)
    reference = str(info.get("APFSContainerReference") or "")
    if not reference:
        return {}
    for container in probe_apfs(run=run)["containers"]:
        if container["container_reference"] == reference:
            return {
                **container,
                "data_volume_uuid": str(info.get("VolumeUUID") or ""),
                "data_volume_encrypted": bool(info.get("Encryption") or info.get("FileVault")),
            }
    return {}


def volume_container(apfs: dict[str, object], volume_uuid: str) -> dict[str, str]:
    matches = []
    for container in apfs.get("containers") or []:
        for volume in container.get("volumes") or []:
            if volume.get("volume_uuid") == volume_uuid:
                matches.append(
                    {
                        "container_reference": str(container.get("container_reference") or ""),
                        "container_uuid": str(container.get("container_uuid") or ""),
                    }
                )
    return matches[0] if len(matches) == 1 else {}


def probe_time_machine_excluded(
    path: str, *, run: Run = subprocess.run
) -> bool:
    completed = run(
        ["/usr/bin/tmutil", "isexcluded", path],
        capture_output=True,
        check=False,
        text=True,
    )
    if completed.returncode != 0:
        return False
    output = completed.stdout or ""
    if isinstance(output, bytes):
        output = output.decode(errors="replace")
    return "[Excluded]" in output
