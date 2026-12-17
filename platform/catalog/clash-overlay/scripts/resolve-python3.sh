#!/usr/bin/env bash
# Find a python3 with PyYAML, self-healing when Homebrew's python3 loses it
# after a minor-version bump (site-packages path changes, pip install --user
# from the old version doesn't carry over). Source this and call
# resolve_python3, which echoes the chosen interpreter path on success.
#
# Root cause this guards against: the launchd merge-overlay agent uses a
# fixed PATH that prefers /opt/homebrew/bin/python3; when that interpreter's
# minor version changes, PyYAML silently stops importing and the agent fails
# every run without surfacing anywhere a human would see it.

resolve_python3() {
  # Tests override RESOLVE_PYTHON3_CANDIDATES (bash array) to inject fakes
  # without touching the real interpreters.
  local -a candidates=(
    "/opt/homebrew/bin/python3"
    "/usr/local/bin/python3"
    "/usr/bin/python3"
  )
  if [[ -n "${RESOLVE_PYTHON3_CANDIDATES+set}" ]]; then
    candidates=("${RESOLVE_PYTHON3_CANDIDATES[@]}")
  fi
  local c
  for c in "${candidates[@]}"; do
    if [[ -x "$c" ]] && "$c" -c "import yaml" >/dev/null 2>&1; then
      echo "$c"
      return 0
    fi
  done
  # None has PyYAML — try to self-heal by installing it for the first
  # working interpreter. Homebrew's python3 is PEP 668 externally-managed,
  # so a plain `pip install --user` is refused; --user --break-system-packages
  # is safe here because it only touches the per-user site-packages directory,
  # not Homebrew's own managed environment.
  for c in "${candidates[@]}"; do
    if [[ -x "$c" ]]; then
      if "$c" -m pip install --user --break-system-packages --quiet pyyaml >/dev/null 2>&1 \
        && "$c" -c "import yaml" >/dev/null 2>&1; then
        echo "$c"
        return 0
      fi
    fi
  done
  return 1
}
