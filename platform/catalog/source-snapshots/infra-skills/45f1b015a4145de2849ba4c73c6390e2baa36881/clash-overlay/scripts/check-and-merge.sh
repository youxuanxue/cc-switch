#!/usr/bin/env bash
# 检测 merged 配置漂移 → 捕获 ClashX 订阅覆盖 → 重新 merge overlay
set -euo pipefail
CLASH_DIR="${HOME}/.config/clash"
MERGE="${CLASH_DIR}/scripts/merge_clash_config.py"
OUT_NAME="$(python3 "$MERGE" --print-output)"
OUT="${CLASH_DIR}/${OUT_NAME}"
RAW="${CLASH_DIR}/subscription/raw.yaml"
LOG="/tmp/clash-merge-overlay.log"

log() {
  printf '%s %s\n' "$(date '+%Y-%m-%dT%H:%M:%S%z')" "$*" >>"$LOG"
}

if python3 "$MERGE" --check >>"$LOG" 2>&1; then
  exit 0
fi

log "drift detected — rebuilding from subscription snapshot"

mkdir -p "${CLASH_DIR}/subscription"

# ClashX 更新订阅常会直接覆盖 merged 文件且不含 overlay 特征
if [[ -f "$OUT" ]] && ! grep -q 'edge-us3-oh1' "$OUT" 2>/dev/null; then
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

if python3 "$MERGE" --reload >>"$LOG" 2>&1; then
  log "merge complete"
else
  log "ERROR: merge failed"
  exit 1
fi
