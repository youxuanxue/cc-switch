#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
area="${1:-all}"
case "$area" in
  all|frontend|backend|changed) ;;
  *) printf 'Usage: bash scripts/preflight.sh [all|frontend|backend|changed]\n' >&2; exit 2 ;;
esac

FRONTEND_PATHS=(
  src
  tests
  scripts
  platform
  package.json
  pnpm-lock.yaml
  tsconfig.json
  tsconfig.node.json
  vite.config.ts
  vitest.config.ts
  playwright.config.ts
  knip.json
  tailwind.config.js
  tailwind.config.ts
  postcss.config.js
  postcss.config.cjs
  index.html
  .prettierrc
  .prettierrc.json
  eslint.config.js
  eslint.config.mjs
)

BACKEND_PATHS=(
  src-tauri
  tests/fixtures
  platform
  rust-toolchain.toml
  scripts/preflight.sh
)

hash_stdin() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 | awk '{print $1}'
  else
    return 1
  fi
}

resolve_rust_runner() {
  local requested="${PREFLIGHT_RUST_RUNNER:-auto}"
  case "$requested" in
    nextest) printf 'nextest\n' ;;
    cargo-test) printf 'cargo-test\n' ;;
    auto)
      if command -v cargo-nextest >/dev/null 2>&1; then
        printf 'nextest\n'
      else
        printf 'cargo-test\n'
      fi
      ;;
    *)
      printf 'Invalid PREFLIGHT_RUST_RUNNER: %s (expected auto|nextest|cargo-test)\n' "$requested" >&2
      exit 2
      ;;
  esac
}

RUST_RUNNER="$(resolve_rust_runner)"

cache_enabled() {
  [[ "${CI:-}" != "true" && "${PREFLIGHT_NO_CACHE:-0}" != "1" ]]
}

cache_dir() {
  printf '%s\n' "${PREFLIGHT_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/cc-switch-preflight}"
}

existing_paths() {
  local out=()
  local p
  for p in "$@"; do
    [[ -e "$p" ]] && out+=("$p")
  done
  if (( ${#out[@]} > 0 )); then
    printf '%s\n' "${out[@]}"
  fi
}

stack_fingerprint() {
  local stack="$1"
  git rev-parse --is-inside-work-tree >/dev/null 2>&1 || return 1

  local paths=()
  if [[ "$stack" == "frontend" ]]; then
    while IFS= read -r line; do
      [[ -n "$line" ]] && paths+=("$line")
    done < <(existing_paths "${FRONTEND_PATHS[@]}")
  else
    while IFS= read -r line; do
      [[ -n "$line" ]] && paths+=("$line")
    done < <(existing_paths "${BACKEND_PATHS[@]}")
  fi
  (( ${#paths[@]} > 0 )) || return 1

  {
    printf 'stack=%s\n' "$stack"
    if [[ "$stack" == "backend" ]]; then
      printf 'runner=%s\n' "$RUST_RUNNER"
      rustc -V 2>/dev/null || true
    else
      node -v 2>/dev/null || true
    fi
    git ls-files -s -- "${paths[@]}" 2>/dev/null || true
    git diff --cached -- "${paths[@]}" 2>/dev/null || true
    git diff -- "${paths[@]}" 2>/dev/null || true
    while IFS= read -r untracked; do
      [[ -n "$untracked" && -f "$untracked" ]] || continue
      printf 'untracked=%s\n' "$untracked"
      hash_stdin < "$untracked" || true
    done < <(git ls-files --others --exclude-standard -- "${paths[@]}" 2>/dev/null || true)
  } | hash_stdin
}

is_frontend_file() {
  case "$1" in
    src/*|tests/*|scripts/*|platform/*|package.json|pnpm-lock.yaml|tsconfig*.json|vite.config.*|vitest.config.*|playwright.config.*|knip.json|tailwind.config.*|postcss.config.*|index.html|.prettierrc*|eslint.config.*)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

is_backend_file() {
  case "$1" in
    src-tauri/*|tests/fixtures/*|platform/*|rust-toolchain.toml|scripts/preflight.sh|.github/workflows/ci.yml)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

run_frontend=0
run_backend=0
case "$area" in
  all)
    run_frontend=1
    run_backend=1
    ;;
  frontend)
    run_frontend=1
    ;;
  backend)
    run_backend=1
    ;;
  changed)
    base="${PREFLIGHT_BASE:-origin/main}"
    if git rev-parse --verify "$base" >/dev/null 2>&1; then
      changed_files="$(
        {
          git diff --name-only "$base" 2>/dev/null || true
          git ls-files --others --exclude-standard 2>/dev/null || true
        } | sort -u
      )"
      while IFS= read -r file; do
        [[ -n "$file" ]] || continue
        is_frontend_file "$file" && run_frontend=1
        is_backend_file "$file" && run_backend=1
      done <<< "$changed_files"
    else
      run_frontend=1
      run_backend=1
    fi
    ;;
esac

failed=0
stack_failed=0
check() {
  local label="$1"
  shift
  if "$@"; then
    printf 'PASS: %s\n' "$label"
  else
    printf 'FAIL: %s\n' "$label" >&2
    failed=1
    stack_failed=1
  fi
}

run_frontend_stack() {
  local fp=""
  if cache_enabled; then
    fp="$(stack_fingerprint frontend || true)"
  fi
  if [[ -n "$fp" && -f "$(cache_dir)/frontend-${fp}.pass" ]]; then
    printf 'PASS (cached): frontend [%s]\n' "${fp:0:12}"
    return 0
  fi
  stack_failed=0
  check typecheck pnpm typecheck
  check formatting pnpm format:check
  check unused-code pnpm knip
  check renderer-build pnpm build:renderer
  check unit-tests pnpm test:unit
  check cursor-session-ssot node scripts/check-cursor-session-ssot.mjs
  check session-chrome-ssot node scripts/check-session-chrome-ssot.mjs
  check session-live-ssot node scripts/check-session-live-ssot.mjs
  check skills-core-ssot node scripts/check-skills-core-ssot.mjs
  check gemini-model-fetch-ssot node scripts/check-gemini-model-fetch-ssot.mjs
  CC_SWITCH_REQUIRE_FORK_CONTRACTS=1 check browser-acceptance pnpm test:e2e
  if [[ "$stack_failed" -eq 0 && -n "$fp" ]]; then
    mkdir -p "$(cache_dir)"
    : > "$(cache_dir)/frontend-${fp}.pass"
  fi
  return "$stack_failed"
}

run_backend_stack() {
  local fp=""
  if cache_enabled; then
    fp="$(stack_fingerprint backend || true)"
  fi
  if [[ -n "$fp" && -f "$(cache_dir)/backend-${fp}.pass" ]]; then
    printf 'PASS (cached): backend [%s]\n' "${fp:0:12}"
    return 0
  fi
  stack_failed=0
  check rust-format cargo fmt --check --manifest-path src-tauri/Cargo.toml
  check clippy cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
  if [[ "$RUST_RUNNER" == "nextest" ]]; then
    if [[ "${CI:-}" == "true" ]]; then
      check rust-tests cargo nextest run --manifest-path src-tauri/Cargo.toml --profile ci
    else
      check rust-tests cargo nextest run --manifest-path src-tauri/Cargo.toml --no-fail-fast
    fi
  else
    check rust-tests cargo test --manifest-path src-tauri/Cargo.toml
  fi
  if [[ "$stack_failed" -eq 0 && -n "$fp" ]]; then
    mkdir -p "$(cache_dir)"
    : > "$(cache_dir)/backend-${fp}.pass"
  fi
  return "$stack_failed"
}

parallel_enabled() {
  if [[ -n "${PREFLIGHT_PARALLEL:-}" ]]; then
    [[ "$PREFLIGHT_PARALLEL" == "1" ]]
  else
    [[ "${CI:-}" != "true" ]]
  fi
}

check whitespace git diff --check
# Cheap, deterministic platform content hygiene and privacy verification (offline).
check platform-content python3 -I -B scripts/check-platform-content.py --self-contained --platform platform

if [[ "$run_frontend" -eq 1 && "$run_backend" -eq 1 ]] && parallel_enabled; then
  log_dir="$(mktemp -d "${TMPDIR:-/tmp}/cc-switch-preflight-XXXXXX")"
  trap 'rm -rf "$log_dir"' EXIT
  ( run_frontend_stack ) >"$log_dir/frontend.log" 2>&1 &
  fe_pid=$!
  ( run_backend_stack ) >"$log_dir/backend.log" 2>&1 &
  be_pid=$!
  fe_rc=0
  be_rc=0
  wait "$fe_pid" || fe_rc=$?
  wait "$be_pid" || be_rc=$?
  cat "$log_dir/frontend.log"
  cat "$log_dir/backend.log"
  if [[ "$fe_rc" -ne 0 || "$be_rc" -ne 0 ]]; then
    failed=1
  fi
else
  if [[ "$run_frontend" -eq 1 ]]; then
    run_frontend_stack || failed=1
  elif [[ "$area" == "changed" ]]; then
    printf 'SKIP: frontend (no frontend files changed)\n'
  fi

  if [[ "$run_backend" -eq 1 ]]; then
    run_backend_stack || failed=1
  elif [[ "$area" == "changed" ]]; then
    printf 'SKIP: backend (no backend files changed)\n'
  fi
fi

exit "$failed"
