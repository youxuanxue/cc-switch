#!/usr/bin/env bash
# Hetzner edge Trojan 健康探测：ClashX delay API + macOS 通知（仅状态变化时）
set -euo pipefail

STATE_DIR="${HOME}/.cache/clash-edge-health"
FAIL_FILE="${STATE_DIR}/fail-count"
NOTIFY_STATE_FILE="${STATE_DIR}/notify-state"
THRESHOLD="${CLASH_EDGE_FAIL_THRESHOLD:-2}"
PROBE_URL="${CLASH_EDGE_PROBE_URL:-https://www.gstatic.com/generate_204}"
PROBE_TIMEOUT_MS="${CLASH_EDGE_PROBE_TIMEOUT_MS:-5000}"
LOG="/tmp/clash-edge-health.log"
NOTIFY_SENDER="${CLASH_EDGE_NOTIFY_SENDER:-Clash Edge}"
CLASHX_DOMAIN="${CLASH_EDGE_CLASHX_DOMAIN:-com.west2online.ClashX}"

declare -a NODES=(
  "edge-uk1-hz"
  "edge-uk2-hz"
  "edge-us4-hz"
  "edge-us5-hz"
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

# shellcheck source=./notify-lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/notify-lib.sh"

read_fail_count() {
  [[ -f "$FAIL_FILE" ]] && cat "$FAIL_FILE" || echo 0
}

write_fail_count() {
  printf '%s' "$1" >"${FAIL_FILE}.tmp"
  mv "${FAIL_FILE}.tmp" "$FAIL_FILE"
}

clash_api() {
  local port secret
  port="$(defaults read "$CLASHX_DOMAIN" apiPort 2>/dev/null || true)"
  secret="$(defaults read "$CLASHX_DOMAIN" api-secret 2>/dev/null || true)"
  if [[ -z "${port:-}" || ! "$port" =~ ^[0-9]+$ ]]; then
    echo ""
    return 1
  fi
  printf 'http://127.0.0.1:%s\n%s\n' "$port" "${secret:-}"
}

probe_node() {
  local name="$1"
  local api_base="$2"
  local secret="$3"
  local enc body delay
  enc="$(python3 -c 'import urllib.parse,sys; print(urllib.parse.quote(sys.argv[1], safe=""))' "$name")"
  body="$(
    curl -sS --max-time 8 \
      ${secret:+-H "Authorization: Bearer ${secret}"} \
      "${api_base}/proxies/${enc}/delay?timeout=${PROBE_TIMEOUT_MS}&url=$(python3 -c 'import urllib.parse,sys; print(urllib.parse.quote(sys.argv[1], safe=""))' "$PROBE_URL")" \
      2>/dev/null
  )" || body=""
  delay="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1] or "{}"); print(d.get("delay") or 0)' "$body" 2>/dev/null || echo 0)"
  if [[ "$delay" =~ ^[0-9]+$ && "$delay" -gt 0 ]]; then
    echo "ok(delay=${delay}ms)"
    return 0
  fi
  echo "fail(${body:-no-response})"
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

API_INFO="$(clash_api || true)"
API_BASE="$(printf '%s' "$API_INFO" | sed -n '1p')"
API_SECRET="$(printf '%s' "$API_INFO" | sed -n '2p')"
if [[ -z "$API_BASE" ]]; then
  log "ERROR: ClashX API unavailable (defaults apiPort)"
  exit 1
fi

healthy=0
failed=()
for name in "${NODES[@]}"; do
  if result="$(probe_node "$name" "$API_BASE" "$API_SECRET")"; then
    healthy=$((healthy + 1))
    log "${name} ${result}"
  else
    failed+=("${name} ${result}")
    log "${name} ${result}"
  fi
done

prev_notify_state="$(read_notify_state)"

if [[ "$healthy" -eq "${#NODES[@]}" ]]; then
  write_fail_count 0
  log "all ${#NODES[@]} hcloud edge nodes healthy"
  if [[ "$prev_notify_state" == "degraded" ]]; then
    notify "已恢复" "四路 Hetzner Edge Trojan 均正常。点击查看日志"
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
