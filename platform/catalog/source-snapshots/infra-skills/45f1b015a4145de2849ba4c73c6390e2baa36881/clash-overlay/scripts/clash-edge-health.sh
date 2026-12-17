#!/usr/bin/env bash
# Edge SOCKS 健康探测：四节点 Anthropic 探针 + macOS 通知（仅状态变化时）
set -euo pipefail

STATE_DIR="${HOME}/.cache/clash-edge-health"
FAIL_FILE="${STATE_DIR}/fail-count"
NOTIFY_STATE_FILE="${STATE_DIR}/notify-state"
THRESHOLD="${CLASH_EDGE_FAIL_THRESHOLD:-2}"
PROBE_URL="${CLASH_EDGE_PROBE_URL:-https://api.anthropic.com/v1/models}"
LOG="/tmp/clash-edge-health.log"
NOTIFY_SENDER="${CLASH_EDGE_NOTIFY_SENDER:-Clash Edge}"

declare -a NODES=(
  "1107:edge-us3-oh1"
  "1109:edge-us4-or1"
  "1108:edge-us5-or2"
  "1114:edge-us6-oh3"
)

mkdir -p "$STATE_DIR"

log() {
  printf '%s %s\n' "$(date '+%Y-%m-%dT%H:%M:%S%z')" "$*" >>"$LOG"
}

read_notify_state() {
  [[ -f "$NOTIFY_STATE_FILE" ]] && cat "$NOTIFY_STATE_FILE" || echo "healthy"
}

write_notify_state() {
  printf '%s' "$1" >"${NOTIFY_STATE_FILE}.tmp"
  mv "${NOTIFY_STATE_FILE}.tmp" "$NOTIFY_STATE_FILE"
}

escape_applescript() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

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
    esc_msg="$(escape_applescript "$msg")"
    esc_title="$(escape_applescript "$title")"
    osascript -e "display notification \"${esc_msg}\" with title \"${NOTIFY_SENDER}: ${esc_title}\"" \
      2>/dev/null || true
  fi
}

read_fail_count() {
  [[ -f "$FAIL_FILE" ]] && cat "$FAIL_FILE" || echo 0
}

write_fail_count() {
  printf '%s' "$1" >"${FAIL_FILE}.tmp"
  mv "${FAIL_FILE}.tmp" "$FAIL_FILE"
}

probe_socks() {
  local port="$1"
  local code
  code="$(curl -sS --max-time 12 -x "socks5h://127.0.0.1:${port}" \
    -H "x-api-key: clash-edge-probe" \
    -o /dev/null -w '%{http_code}' \
    "$PROBE_URL" 2>/dev/null)" || code="000"
  code="${code:-000}"
  if [[ "$code" == "401" ]]; then
    echo "ok"
    return 0
  fi
  echo "fail(http=${code})"
  return 1
}

short_failed_list() {
  local parts=() entry node
  for entry in "${failed[@]}"; do
    node="${entry%% *}"
    parts+=("$node")
  done
  local IFS=', '
  echo "${parts[*]}"
}

healthy=0
failed=()
for entry in "${NODES[@]}"; do
  port="${entry%%:*}"
  name="${entry#*:}"
  if result="$(probe_socks "$port")"; then
    healthy=$((healthy + 1))
    log "${name}:${port} ok"
  else
    failed+=("${name}:${port} ${result}")
    log "${name}:${port} ${result}"
  fi
done

prev_notify_state="$(read_notify_state)"

if [[ "$healthy" -eq "${#NODES[@]}" ]]; then
  write_fail_count 0
  log "all ${#NODES[@]} edge nodes healthy"
  if [[ "$prev_notify_state" == "degraded" ]]; then
    notify "已恢复" "四路 Edge SOCKS 均正常（401）。点击查看日志"
    write_notify_state "healthy"
  fi
  exit 0
fi

fails="$(read_fail_count)"
fails=$((fails + 1))
write_fail_count "$fails"
summary="healthy=${healthy}/${#NODES[@]} failed: ${failed[*]}"
log "degraded (${fails}/${THRESHOLD}) ${summary}"

if [[ "$fails" -ge "$THRESHOLD" && "$prev_notify_state" != "degraded" ]]; then
  notify "Edge 异常" "${healthy}/${#NODES[@]} 正常；异常: $(short_failed_list)。点击查看日志"
  write_notify_state "degraded"
fi
exit 1
