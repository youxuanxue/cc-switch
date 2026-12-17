"""Host OS helpers with PATH-resistant fallbacks for agent / LaunchAgent envs."""

from __future__ import annotations

import os
import shutil


def resolve_lsof() -> str | None:
    """Locate ``lsof`` even when PATH omits ``/usr/sbin`` (common in agent shells)."""
    found = shutil.which("lsof")
    if found:
        return found
    for candidate in ("/usr/sbin/lsof", "/usr/bin/lsof"):
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None
