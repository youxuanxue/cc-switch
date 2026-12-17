#!/usr/bin/env bash
# Shared macOS notification helper for clash-overlay scripts.
# Source this, then set LOG and NOTIFY_SENDER before calling notify().
#
# notify() also appends a NOTIFY line to $LOG via log(), so callers must
# define a log() function first (see check-and-merge.sh / clash-edge-health.sh).

notify() {
  local title="$1" msg="$2"
  log "NOTIFY ${title}: ${msg}"
  if command -v terminal-notifier >/dev/null 2>&1; then
    terminal-notifier \
      -title "$NOTIFY_SENDER" \
      -subtitle "$title" \
      -message "$msg" \
      -open "file://${LOG}" \
      2>/dev/null || true
    return
  fi
  if command -v osascript >/dev/null 2>&1; then
    local esc_msg esc_title
    esc_msg="$(printf '%s' "$msg" | sed 's/\\/\\\\/g; s/"/\\"/g')"
    esc_title="$(printf '%s' "$title" | sed 's/\\/\\\\/g; s/"/\\"/g')"
    osascript -e "display notification \"${esc_msg}\" with title \"${NOTIFY_SENDER}: ${esc_title}\"" \
      2>/dev/null || true
  fi
}
