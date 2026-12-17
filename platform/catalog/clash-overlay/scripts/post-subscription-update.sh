#!/usr/bin/env bash
# ClashX 更新订阅后运行：复制最新订阅快照并 merge overlay
set -euo pipefail
CLASH_DIR="${HOME}/.config/clash"
SUB="${CLASH_DIR}/subscription/raw.yaml"
MERGE="${CLASH_DIR}/scripts/merge_clash_config.py"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=./resolve-python3.sh
source "${SCRIPT_DIR}/resolve-python3.sh"
PY3="$(resolve_python3)" || { echo "no python3 with PyYAML found or installable" >&2; exit 1; }
OUT_NAME="$("$PY3" "$MERGE" --print-output)"

# ClashX 通常写入与 UUID 同名的 yaml；取最近修改的非 merged 文件
latest="$(
  find "$CLASH_DIR" -maxdepth 1 -name '*.yaml' \
    ! -name 'config.yaml' \
    ! -name "${OUT_NAME}" \
    -print0 2>/dev/null \
    | xargs -0 ls -t 2>/dev/null \
    | head -1
)"

if [[ -z "${latest:-}" ]]; then
  echo "未找到订阅 yaml，请先在 ClashX 更新订阅" >&2
  exit 1
fi

cp "$latest" "$SUB"
echo "subscription → $SUB (from $(basename "$latest"))"
exec "$PY3" "$MERGE" --reload "$@"
