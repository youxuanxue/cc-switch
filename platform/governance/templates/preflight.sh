#!/usr/bin/env bash
# Platform governance preflight: no legacy sync, cloud bootstrap, or scheduler.
set -u
if [ -n "${PREFLIGHT_REPO_ROOT:-}" ] && [ -d "$PREFLIGHT_REPO_ROOT" ]; then
    REPO_ROOT="$PREFLIGHT_REPO_ROOT"
elif REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"; then
    :
else
    printf '%s\n' 'preflight: project root required' >&2
    exit 2
fi
GOVERNANCE_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PYTHON_BIN="${PYTHON_BIN:-$(command -v python3 2>/dev/null || command -v python 2>/dev/null)}"
[ -n "$PYTHON_BIN" ] || { printf '%s\n' 'preflight: Python not found' >&2; exit 2; }
cd "$REPO_ROOT" || exit 2
errors=0
run_check() {
    name="$1"
    shift
    if "$PYTHON_BIN" "$GOVERNANCE_ROOT/scripts/$name" "$@"; then
        printf 'ok: %s\n' "$name"
    else
        printf 'FAIL: %s\n' "$name" >&2
        errors=$((errors + 1))
    fi
}
run_check check_approved_docs.py
run_check check_workflow_yaml.py
run_check check_review_record.py
run_check check_skill_manifest.py
run_check check_codex_skill_limits.py --root "$REPO_ROOT"
if [ -f .agent-context-budget.json ]; then
    run_check check_agent_context.py --root "$REPO_ROOT"
fi
run_check check_deleted_file_refs.py
run_check check_existence_only_tests.py
run_check check_high_risk_anchor.py --base "${PREFLIGHT_BASE:-origin/main}"
run_check check_release_skip_ci_safety.py --base "${PREFLIGHT_BASE:-origin/main}"
run_check check_silent_error_swallow.py --base "${PREFLIGHT_BASE:-origin/main}"
run_check check_web_surface_alignment.py --base "${PREFLIGHT_BASE:-origin/main}"
run_check review/loop_state.py selftest
run_check review/pipeline.py selftest
if [ -f .preflight/layer-deps.json ]; then
    run_check check_layer_dependency_inversion.py --config .preflight/layer-deps.json
fi
if [ -f AGENTS.md ] && grep -q 'dev-rules:codex BEGIN' AGENTS.md 2>/dev/null; then
    run_check gen_codex_agents.py --project "$REPO_ROOT" --check
fi
if [ "$errors" -ne 0 ]; then
    printf 'preflight: FAIL (%s checks)\n' "$errors" >&2
    exit 1
fi
printf '%s\n' 'preflight: PASS'
