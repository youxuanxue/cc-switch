#!/usr/bin/env bash
# 检测 merged 配置漂移 → 捕获 ClashX 订阅覆盖 → 重新 merge overlay
set -euo pipefail
CLASH_DIR="${HOME}/.config/clash"
MERGE="${CLASH_DIR}/scripts/merge_clash_config.py"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOG="/tmp/clash-merge-overlay.log"
NOTIFY_SENDER="${CLASH_MERGE_NOTIFY_SENDER:-Clash Overlay}"

log() {
  printf '%s %s\n' "$(date '+%Y-%m-%dT%H:%M:%S%z')" "$*" >>"$LOG"
}

# shellcheck source=./notify-lib.sh
source "${SCRIPT_DIR}/notify-lib.sh"
# shellcheck source=./resolve-python3.sh
source "${SCRIPT_DIR}/resolve-python3.sh"
PY3="$(resolve_python3 2>>"$LOG")" || {
  log "ERROR: no python3 with PyYAML found or installable"
  notify "merge 失败" "找不到带 PyYAML 的 python3，tailnet/ts.net 分流规则可能未生效 — 查看 ${LOG}"
  exit 1
}

OUT_NAME="$("$PY3" "$MERGE" --print-output)"
OUT="${CLASH_DIR}/${OUT_NAME}"
RAW="${CLASH_DIR}/subscription/raw.yaml"

if "$PY3" "$MERGE" --check >>"$LOG" 2>&1; then
  exit 0
fi

log "drift detected — rebuilding from subscription snapshot"

mkdir -p "${CLASH_DIR}/subscription"

# ClashX 更新订阅常会直接覆盖 merged 文件且不含 overlay 特征
if [[ -f "$OUT" ]] && ! grep -q 'edge-uk1-hz' "$OUT" 2>/dev/null; then
  cp "$OUT" "$RAW"
  log "captured raw subscription from overwritten ${OUT_NAME}"
else
  latest="$(
    find "$CLASH_DIR" -maxdepth 1 -name '*.yaml' \
      ! -name 'config.yaml' \
      ! -name "${OUT_NAME}" \
      -print0 2>/dev/null \
      | xargs -0 ls -t 2>/dev/null \
      | head -1
  )"
  if [[ -n "${latest:-}" ]]; then
    cp "$latest" "$RAW"
    log "updated raw from $(basename "$latest")"
  elif [[ ! -f "$RAW" ]]; then
    log "ERROR: no subscription/raw.yaml and no source yaml"
    exit 1
  fi
fi

if "$PY3" "$MERGE" --reload >>"$LOG" 2>&1; then
  log "merge complete"
else
  log "ERROR: merge failed"
  notify "merge 失败" "overlay merge 执行出错，tailnet/ts.net 分流规则可能未生效 — 查看 ${LOG}"
  exit 1
fi
