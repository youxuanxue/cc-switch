import { afterEach, describe, expect, it } from "vitest";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";
import { spawnSync } from "node:child_process";

const checkerPath = resolve(
  process.cwd(),
  "scripts/check-session-live-ssot.mjs",
);
const fixtureRoots: string[] = [];

function writeFixtureFile(root: string, path: string, source: string) {
  const absolutePath = resolve(root, path);
  mkdirSync(dirname(absolutePath), { recursive: true });
  writeFileSync(absolutePath, source);
}

function conformingSources(): Record<string, string> {
  return {
    "src-tauri/src/session_manager/providers/codex.rs": `
fn scan() { super::codex_resume::resume_command(); }
fn resume_provider_refreshes_on_cache_hit_and_preserves_rollout() {}
`,
    "src-tauri/src/session_manager/providers/codex_resume.rs": `
fn missing_provider_uses_current_config_not_a_hardcoded_id() {}
`,
    "src-tauri/src/session_manager/resume.rs": `
fn is_cc_switch_binary_command(command: &str) -> bool {
    command_basename(first) == "cc-switch"
}
pub fn is_inspector_noise(command: &str) -> bool {
    if is_cc_switch_binary_command(command) {
        return true;
    }
    false
}
pub fn find_live_writer() {}
pub fn decide_resume() {}
pub fn resume_decision_for_session() {}
#[cfg(test)]
mod tests {
    fn one_live_body_invariant_holds_for_every_session_runner_with_cc_switch_workspace() {}
}
`,
    "src-tauri/src/commands/session_manager.rs": `
#[tauri::command]
pub async fn launch_session_terminal() {
    let decision = resume_decision_for_session();
}

#[tauri::command]
pub async fn spawn_session_pty() {
    let decision = resume_decision_for_session();
}
`,
    "src-tauri/src/services/cursor_official.rs": `
fn reuse_live_session() {
    let decision = resume_decision_for_session();
}
fn launch_resume_with() {
    let live_source = live_writer_source_path(&record.metadata_path);
    if let Some(result) = reuse_live_session(session_id, Some(&live_source)) {}
}
`,
    "src-tauri/src/session_manager/providers/cursor.rs": `
fn chat_live_probe_source_path(chat_dir: &Path) {
  let store_path = chat_dir.join("store.db");
}
#[cfg(test)]
mod tests {
  fn prune_retains_active_chat_with_store_db_but_no_metadata() {}
  fn retains_project_bucket_after_last_chat_is_deleted() {}
  fn prune_never_removes_project_bucket_with_unknown_content() {}
}
`,
    "src/components/sessions/LiveTerminalPane.tsx": `
export function LiveTerminalPane({ onBlocked }) {
  if (result.kind === "focused") {
    toast.error(t("sessionManager.liveTerminalAlreadyLive"));
    onBlocked?.();
  }
  if (result.kind === "occupied") {
    toast.error("occupied");
    onBlocked?.();
  }
}
`,
    "src/components/sessions/liveTerminalSpawn.ts": `
export async function spawnCursorLiveTerminal() {
  return cursorApi.spawnSessionPty({});
}
export async function spawnProviderLiveTerminal() {
  return sessionsApi.spawnPty({});
}
`,
    "src/components/sessions/useSessionLiveTerminal.ts": `
export function useSessionLiveTerminal({ cursorPrimaryAction }) {
  if (readerSession.providerId === "cursor") {
    if (!cursorPrimaryAction || cursorPrimaryAction.disabled) {
      return { kind: "unavailable" };
    }
    return spawnCursorLiveTerminal({});
  }
  return spawnProviderLiveTerminal({});
}
`,
    "src/components/sessions/SessionManagerPage.tsx": `
import { useSessionLiveTerminal } from "./useSessionLiveTerminal";
export function SessionManagerPage() {
  useSessionLiveTerminal({});
  return null;
}
`,
    "src-tauri/src/session_manager/mod.rs": `
fn classify() {
  if codeg_sidebar.is_session_protected("test") {}
}
`,
    "src-tauri/src/session_manager/prune.rs": `
fn prune() {
  let _ = codeg::prune_non_sidebar_codeg_state();
}
`,
    "src-tauri/src/session_manager/wts.rs": `
const WORKTREE_MARKERS: [&str; 3] = ["-wt-", "-main-", "-task-"];
fn assess() {
  if sidebar.is_open_folder(&path) {}
}
`,
  };
}

function createFixture(overrides: Record<string, string> = {}) {
  const root = mkdtempSync(resolve(tmpdir(), "cc-switch-live-ssot-"));
  fixtureRoots.push(root);
  const sources = { ...conformingSources(), ...overrides };
  for (const [path, source] of Object.entries(sources)) {
    writeFixtureFile(root, path, source);
  }
  return root;
}

function runChecker(root: string) {
  const result = spawnSync(process.execPath, [checkerPath, "--root", root], {
    encoding: "utf8",
  });
  return {
    status: result.status ?? 1,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
  };
}

afterEach(() => {
  while (fixtureRoots.length > 0) {
    const root = fixtureRoots.pop();
    if (root) rmSync(root, { recursive: true, force: true });
  }
});

describe("check-session-live-ssot", () => {
  it("rejects bypassing Codex provider-aware resume generation", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/session_manager/providers/codex.rs": `
fn scan() { format!("codex resume {session_id}"); }
fn resume_provider_refreshes_on_cache_hit_and_preserves_rollout() {}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain(
      "shared provider-aware resume command owner",
    );
  });

  it("passes against the real repository", () => {
    const result = runChecker(process.cwd());
    expect(result.stderr).toBe("");
    expect(result.stdout).toContain("session-live-ssot: PASS");
    expect(result.status).toBe(0);
  });

  it("passes a conforming fixture", () => {
    const result = runChecker(createFixture());
    expect(result.stderr).toBe("");
    expect(result.stdout).toContain("session-live-ssot: PASS");
    expect(result.status).toBe(0);
  });

  it("rejects contains(cc-switch) inspector-noise antipattern", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/session_manager/resume.rs": `
pub fn is_inspector_noise(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    if lower.contains("cc-switch") {
        return true;
    }
    false
}
pub fn find_live_writer() {}
pub fn decide_resume() {}
pub fn resume_decision_for_session() {}
#[cfg(test)]
mod tests {
    fn one_live_body_invariant_holds_for_every_session_runner_with_cc_switch_workspace() {}
}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_NOISE_ANTIPATTERN");
  });

  it("rejects launch paths that skip resume_decision_for_session", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/commands/session_manager.rs": `
#[tauri::command]
pub async fn launch_session_terminal() {
    launch_terminal();
}

#[tauri::command]
pub async fn spawn_session_pty() {
    let decision = resume_decision_for_session();
}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_LAUNCH_CONSUMER");
  });

  it("rejects LiveTerminalPane that does not block focused live sessions", () => {
    const result = runChecker(
      createFixture({
        "src/components/sessions/LiveTerminalPane.tsx": `
export function LiveTerminalPane({ onBlocked }) {
  if (result.kind === "focused") {
    toast.success("focused");
  }
  if (result.kind === "occupied") {
    onBlocked?.();
  }
}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_TERMINAL_BLOCK");
  });

  it("rejects Cursor cleanup that skips store.db without metadata", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/session_manager/providers/cursor.rs": `
fn chat_live_probe_source_path(chat_dir: &Path) {
  let meta_path = chat_dir.join("meta.json");
}
#[cfg(test)]
mod tests {
  fn prune_retains_active_chat_with_store_db_but_no_metadata() {}
  fn retains_project_bucket_after_last_chat_is_deleted() {}
  fn prune_never_removes_project_bucket_with_unknown_content() {}
}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_PRUNE_SAFETY");
    expect(result.stderr).toContain("must probe store.db");
  });

  it("rejects non-recursive Cursor project-bucket deletion", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/session_manager/providers/cursor.rs": `
fn chat_live_probe_source_path(chat_dir: &Path) {
  let store_path = chat_dir.join("store.db");
}
fn cleanup_bucket(bucket: &Path) {
  fs::remove_dir(bucket);
}
#[cfg(test)]
mod tests {
  fn prune_retains_active_chat_with_store_db_but_no_metadata() {}
  fn retains_project_bucket_after_last_chat_is_deleted() {}
  fn prune_never_removes_project_bucket_with_unknown_content() {}
}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_PRUNE_SAFETY");
    expect(result.stderr).toContain("never remove a project bucket");
  });

  it("rejects recursive Cursor project-bucket deletion", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/session_manager/providers/cursor.rs": `
fn chat_live_probe_source_path(chat_dir: &Path) {
  let store_path = chat_dir.join("store.db");
}
fn cleanup_bucket(bucket: &Path) {
  remove_dir_if_present(&bucket, "Cursor Agent CLI project bucket");
}
#[cfg(test)]
mod tests {
  fn prune_retains_active_chat_with_store_db_but_no_metadata() {}
  fn retains_project_bucket_after_last_chat_is_deleted() {}
  fn prune_never_removes_project_bucket_with_unknown_content() {}
}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_PRUNE_SAFETY");
    expect(result.stderr).toContain("never remove a project bucket");
  });

  it("rejects session_manager::mod that skips Codeg sidebar protection", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/session_manager/mod.rs": `
fn classify() {}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_PRUNE_SAFETY");
    expect(result.stderr).toContain("must protect open Codeg sidebar sessions");
  });

  it("rejects session_manager::prune that skips non-sidebar Codeg state prune", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/session_manager/prune.rs": `
fn prune() {}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_PRUNE_SAFETY");
    expect(result.stderr).toContain("must prune non-sidebar Codeg state");
  });

  it("rejects session_manager::wts that misses Codeg sidebar worktree protection", () => {
    const result = runChecker(
      createFixture({
        "src-tauri/src/session_manager/wts.rs": `
const WORKTREE_MARKERS: [&str; 3] = ["-wt-", "-main-", "-task-"];
fn assess() {}
`,
      }),
    );
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("SESSION_LIVE_PRUNE_SAFETY");
    expect(result.stderr).toContain(
      "must protect worktrees currently open in the Codeg sidebar",
    );
  });
});
