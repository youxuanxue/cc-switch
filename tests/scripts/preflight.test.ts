import { afterEach, describe, expect, it } from "vitest";
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { spawnSync } from "node:child_process";

const roots: string[] = [];

interface RunOptions {
  area?: string;
  failCommand?: string;
  env?: Record<string, string>;
  withNextest?: boolean;
  root?: string;
}

function createFakeToolchain(root: string, withNextest: boolean) {
  const binDir = resolve(root, "bin");
  mkdirSync(binDir, { recursive: true });
  const tools = ["git", "pnpm", "node", "cargo", "python3"];
  if (withNextest) {
    tools.push("cargo-nextest");
  }
  for (const name of tools) {
    writeFileSync(
      resolve(binDir, name),
      '#!/bin/bash\nprintf "%s %s\\n" "${0##*/}" "$*" >> "$PREFLIGHT_TEST_LOG"\n' +
        'if [[ "$*" == "test:e2e" ]]; then printf "fork-contracts=%s\\n" "${CC_SWITCH_REQUIRE_FORK_CONTRACTS:-}" >> "$PREFLIGHT_TEST_LOG"; fi\n' +
        'if [[ "${0##*/} $*" == "${PREFLIGHT_TEST_FAIL:-}" ]]; then exit 7; fi\n',
      { mode: 0o755 },
    );
  }
  return binDir;
}

function runPreflight(options: RunOptions = {}) {
  const root =
    options.root ?? mkdtempSync(resolve(tmpdir(), "cc-switch-preflight-"));
  if (!options.root) {
    roots.push(root);
    mkdirSync(resolve(root, "scripts"), { recursive: true });
    writeFileSync(
      resolve(root, "scripts/preflight.sh"),
      readFileSync(resolve(process.cwd(), "scripts/preflight.sh")),
      { mode: 0o755 },
    );
  }
  const script = resolve(root, "scripts/preflight.sh");
  const log = resolve(root, "commands.log");
  writeFileSync(log, "");
  const binDir = createFakeToolchain(root, options.withNextest ?? false);
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    CI: "",
    PREFLIGHT_NO_CACHE: "1",
    PREFLIGHT_RUST_RUNNER: options.withNextest ? "nextest" : "cargo-test",
    PATH: `${binDir}:/usr/bin:/bin`,
    PREFLIGHT_TEST_LOG: log,
    PREFLIGHT_TEST_FAIL: options.failCommand ?? "",
    ...(options.env ?? {}),
  };
  const result = spawnSync(
    "/bin/bash",
    [script, ...(options.area ? [options.area] : [])],
    {
      encoding: "utf8",
      env,
    },
  );
  return {
    root,
    status: result.status,
    output: `${result.stdout}${result.stderr}`,
    commands: readFileSync(log, "utf8"),
  };
}

function createGitFixture() {
  const root = mkdtempSync(resolve(tmpdir(), "cc-switch-preflight-git-"));
  roots.push(root);
  mkdirSync(resolve(root, "scripts"), { recursive: true });
  mkdirSync(resolve(root, "src"), { recursive: true });
  mkdirSync(resolve(root, "src-tauri/src"), { recursive: true });
  mkdirSync(resolve(root, "platform/catalog/xj-review/scripts"), {
    recursive: true,
  });
  writeFileSync(
    resolve(root, "scripts/preflight.sh"),
    readFileSync(resolve(process.cwd(), "scripts/preflight.sh")),
    { mode: 0o755 },
  );
  writeFileSync(resolve(root, "src/app.ts"), "export const a = 1;\n");
  writeFileSync(resolve(root, "src-tauri/src/lib.rs"), "pub fn a() {}\n");
  writeFileSync(
    resolve(root, "platform/catalog/xj-review/scripts/ci_wait.py"),
    "# placeholder\n",
  );

  const git = (args: string[]) => {
    const res = spawnSync("git", args, { cwd: root, encoding: "utf8" });
    if (res.status !== 0) {
      throw new Error(`git ${args.join(" ")} failed: ${res.stderr}`);
    }
  };
  git(["init", "-q"]);
  git(["config", "user.email", "test@example.com"]);
  git(["config", "user.name", "Test"]);
  git(["add", "."]);
  git(["commit", "-q", "-m", "base"]);
  git(["branch", "-M", "main"]);

  // Fake only pnpm, node, cargo, rustc (keep real git + shasum/sha256sum)
  const binDir = resolve(root, "bin");
  mkdirSync(binDir, { recursive: true });
  for (const name of [
    "pnpm",
    "node",
    "cargo",
    "rustc",
    "cargo-nextest",
    "python3",
  ]) {
    writeFileSync(
      resolve(binDir, name),
      "#!/bin/bash\n" +
        'if [[ "${0##*/}" == "rustc" ]]; then echo "rustc 1.95.0"; exit 0; fi\n' +
        'if [[ "${0##*/}" == "node" && "$1" == "-v" ]]; then echo "v22.0.0"; exit 0; fi\n' +
        'printf "%s %s\\n" "${0##*/}" "$*" >> "$PREFLIGHT_TEST_LOG"\n' +
        'if [[ "${0##*/} $*" == "${PREFLIGHT_TEST_FAIL:-}" ]]; then exit 7; fi\n',
      { mode: 0o755 },
    );
  }
  const cacheDir = resolve(root, ".cache");
  const run = (
    area?: string,
    extraEnv: Record<string, string> = {},
    failCommand = "",
  ) => {
    const log = resolve(root, "commands.log");
    writeFileSync(log, "");
    const res = spawnSync(
      "/bin/bash",
      [resolve(root, "scripts/preflight.sh"), ...(area ? [area] : [])],
      {
        encoding: "utf8",
        env: {
          ...process.env,
          CI: "",
          PREFLIGHT_BASE: "main",
          PREFLIGHT_CACHE_DIR: cacheDir,
          PREFLIGHT_NO_CACHE: "0",
          PREFLIGHT_RUST_RUNNER: "auto",
          PATH: `${binDir}:${process.env.PATH}`,
          PREFLIGHT_TEST_LOG: log,
          PREFLIGHT_TEST_FAIL: failCommand,
          ...extraEnv,
        },
      },
    );
    return {
      status: res.status,
      output: `${res.stdout}${res.stderr}`,
      commands: readFileSync(log, "utf8"),
    };
  };
  return { root, run };
}

afterEach(() => {
  for (const root of roots.splice(0))
    rmSync(root, { recursive: true, force: true });
});

describe("preflight exit gate", () => {
  it("runs both stacks by default and falls back to cargo test when nextest is absent", () => {
    const result = runPreflight({ withNextest: false });
    expect(result.status).toBe(0);
    expect(result.commands).toContain("pnpm test:e2e");
    expect(result.commands).toContain("fork-contracts=1");
    expect(result.commands).toContain(
      "python3 -I -B scripts/check-platform-content.py --self-contained --platform platform",
    );
    expect(result.commands).not.toContain("build-platform-release.py");
    expect(result.commands).toContain(
      "cargo test --manifest-path src-tauri/Cargo.toml",
    );
    expect(result.output).not.toContain("FAIL:");
  });

  it("uses cargo nextest run when cargo-nextest is available", () => {
    const local = runPreflight({ withNextest: true });
    expect(local.status).toBe(0);
    expect(local.commands).toContain(
      "cargo nextest run --manifest-path src-tauri/Cargo.toml --no-fail-fast",
    );
    const ci = runPreflight({ withNextest: true, env: { CI: "true" } });
    expect(ci.status).toBe(0);
    expect(ci.commands).toContain(
      "cargo nextest run --manifest-path src-tauri/Cargo.toml --profile ci",
    );
  });

  it("preserves a failed check while collecting later results", () => {
    const result = runPreflight({ failCommand: "pnpm typecheck" });
    expect(result.status).toBe(1);
    expect(result.output).toContain("FAIL: typecheck");
    expect(result.output).toContain("PASS: rust-tests");
  });

  it("lets CI run each stack without requiring the other toolchain", () => {
    const frontend = runPreflight({ area: "frontend" });
    expect(frontend.status).toBe(0);
    expect(frontend.commands).toContain("pnpm test:unit");
    expect(frontend.commands).toContain("fork-contracts=1");
    expect(frontend.commands.match(/check-platform-content\.py/g)).toHaveLength(
      1,
    );
    expect(frontend.commands).not.toContain("cargo ");
    const backend = runPreflight({ area: "backend" });
    expect(backend.status).toBe(0);
    expect(backend.commands).toContain("cargo clippy");
    expect(backend.commands.match(/check-platform-content\.py/g)).toHaveLength(
      1,
    );
    expect(backend.commands).not.toContain("pnpm ");
  });

  it("fails closed when the self-contained platform gate fails", () => {
    const result = runPreflight({
      area: "backend",
      failCommand:
        "python3 -I -B scripts/check-platform-content.py --self-contained --platform platform",
    });
    expect(result.status).toBe(1);
    expect(result.output).toContain("FAIL: platform-content");
    expect(result.output).toContain("PASS: rust-tests");
    expect(result.commands.match(/check-platform-content\.py/g)).toHaveLength(
      1,
    );
    expect(result.commands).not.toContain("--skills");
    expect(result.commands).not.toContain("build-platform-release.py");
  });

  it("rejects an unknown area without silently skipping checks", () => {
    const result = runPreflight({ area: "frontned" });
    expect(result.status).toBe(2);
    expect(result.commands).toBe("");
  });

  it("routes changed mode to only the touched stack", () => {
    const { root, run } = createGitFixture();

    writeFileSync(resolve(root, "src/app.ts"), "export const a = 2;\n");
    const frontendOnly = run("changed", { PREFLIGHT_NO_CACHE: "1" });
    expect(frontendOnly.status).toBe(0);
    expect(frontendOnly.commands).toContain("pnpm test:unit");
    expect(frontendOnly.commands).not.toContain("cargo ");
    expect(frontendOnly.output).toContain("SKIP: backend");

    writeFileSync(resolve(root, "src/app.ts"), "export const a = 1;\n");
    writeFileSync(resolve(root, "src-tauri/src/lib.rs"), "pub fn b() {}\n");
    const backendOnly = run("changed", { PREFLIGHT_NO_CACHE: "1" });
    expect(backendOnly.status).toBe(0);
    expect(backendOnly.commands).toContain("cargo nextest run");
    expect(backendOnly.commands).not.toContain("pnpm ");
    expect(backendOnly.output).toContain("SKIP: frontend");
  });

  it("routes platform/ edits to both stacks in changed mode and invalidates both caches", () => {
    const { root, run } = createGitFixture();

    const warm = run("all");
    expect(warm.status).toBe(0);
    expect(warm.commands).toContain("pnpm test:unit");
    expect(warm.commands).toContain("cargo nextest run");

    writeFileSync(
      resolve(root, "platform/catalog/xj-review/scripts/ci_wait.py"),
      "# updated\n",
    );

    const changed = run("changed", { PREFLIGHT_NO_CACHE: "1" });
    expect(changed.status).toBe(0);
    expect(changed.commands).toContain("pnpm test:unit");
    expect(changed.commands).toContain("cargo nextest run");
    expect(changed.output).not.toContain("SKIP:");

    const afterEdit = run("all");
    expect(afterEdit.status).toBe(0);
    expect(afterEdit.commands).toContain("pnpm test:unit");
    expect(afterEdit.commands).toContain("cargo nextest run");
    expect(afterEdit.output).not.toContain("PASS (cached):");
  });

  it("caches passing stacks by content fingerprint and invalidates on edits or CI", () => {
    const { root, run } = createGitFixture();

    const first = run("all");
    expect(first.status).toBe(0);
    expect(first.commands).toContain("pnpm test:unit");
    expect(first.commands).toContain("cargo nextest run");

    // Edit only frontend: backend must be a cache hit, frontend must re-run
    writeFileSync(resolve(root, "src/app.ts"), "export const a = 3;\n");
    const second = run("all");
    expect(second.status).toBe(0);
    expect(second.commands).toContain("pnpm test:unit");
    expect(second.commands).not.toContain("cargo ");
    expect(second.output).toContain("PASS (cached): backend");

    // CI=true must never reuse local cache
    const ciRun = run("all", { CI: "true" });
    expect(ciRun.status).toBe(0);
    expect(ciRun.commands).toContain("cargo nextest run");

    // Failing backend must not record a cache stamp
    writeFileSync(
      resolve(root, "src-tauri/src/lib.rs"),
      "pub fn broken() {}\n",
    );
    const failed = run(
      "backend",
      {},
      "cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings",
    );
    expect(failed.status).toBe(1);
    const retry = run("backend");
    expect(retry.status).toBe(0);
    expect(retry.commands).toContain("cargo nextest run");
  });

  it("runs frontend and backend concurrently in local all mode and preserves failures", () => {
    const root = mkdtempSync(
      resolve(tmpdir(), "cc-switch-preflight-parallel-"),
    );
    roots.push(root);
    mkdirSync(resolve(root, "scripts"), { recursive: true });
    writeFileSync(
      resolve(root, "scripts/preflight.sh"),
      readFileSync(resolve(process.cwd(), "scripts/preflight.sh")),
      { mode: 0o755 },
    );
    const binDir = resolve(root, "bin");
    mkdirSync(binDir, { recursive: true });
    const log = resolve(root, "commands.log");
    writeFileSync(log, "");
    for (const name of ["git", "pnpm", "node", "cargo"]) {
      writeFileSync(
        resolve(binDir, name),
        "#!/bin/bash\n" +
          'if [[ "${0##*/} $*" == "pnpm typecheck" ]]; then\n' +
          '  : > "$PREFLIGHT_BARRIER_DIR/fe.started"\n' +
          '  i=0; while [[ ! -f "$PREFLIGHT_BARRIER_DIR/be.started" && $i -lt 100 ]]; do sleep 0.02; i=$((i + 1)); done\n' +
          '  [[ -f "$PREFLIGHT_BARRIER_DIR/be.started" ]] && : > "$PREFLIGHT_BARRIER_DIR/overlap"\n' +
          "fi\n" +
          'if [[ "${0##*/} $*" == "cargo fmt --check --manifest-path src-tauri/Cargo.toml" ]]; then\n' +
          '  : > "$PREFLIGHT_BARRIER_DIR/be.started"\n' +
          '  i=0; while [[ ! -f "$PREFLIGHT_BARRIER_DIR/fe.started" && $i -lt 100 ]]; do sleep 0.02; i=$((i + 1)); done\n' +
          "fi\n" +
          'printf "%s %s\\n" "${0##*/}" "$*" >> "$PREFLIGHT_TEST_LOG"\n' +
          'if [[ "${0##*/} $*" == "${PREFLIGHT_TEST_FAIL:-}" ]]; then exit 7; fi\n',
        { mode: 0o755 },
      );
    }
    const barrierDir = resolve(root, "barrier");
    mkdirSync(barrierDir, { recursive: true });
    const result = spawnSync(
      "/bin/bash",
      [resolve(root, "scripts/preflight.sh"), "all"],
      {
        encoding: "utf8",
        env: {
          ...process.env,
          CI: "",
          PREFLIGHT_NO_CACHE: "1",
          PREFLIGHT_PARALLEL: "1",
          PREFLIGHT_RUST_RUNNER: "cargo-test",
          PREFLIGHT_BARRIER_DIR: barrierDir,
          PATH: `${binDir}:/usr/bin:/bin`,
          PREFLIGHT_TEST_LOG: log,
          PREFLIGHT_TEST_FAIL: "pnpm typecheck",
        },
      },
    );
    expect(result.status).toBe(1);
    expect(`${result.stdout}${result.stderr}`).toContain("FAIL: typecheck");
    expect(`${result.stdout}${result.stderr}`).toContain("PASS: rust-tests");
    // Both stacks met at the barrier concurrently (would never overlap serially)
    expect(readFileSync(resolve(barrierDir, "overlap"), "utf8")).toBeDefined();
  });
});
