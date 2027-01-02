import { afterEach, describe, expect, it } from "vitest";
import { spawnSync } from "node:child_process";
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { delimiter, resolve } from "node:path";
import { tmpdir } from "node:os";

const roots: string[] = [];
const scriptPath = resolve(
  process.cwd(),
  "platform/catalog/xj-review/scripts/ci_wait.py",
);
const FULL_HEAD = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const OTHER_HEAD = "f0e1d2c3b4a5968778695a4b3c2d1e0f98765432";

function runCiWait(responses: Record<string, unknown>[], args: string[]) {
  const root = mkdtempSync(resolve(tmpdir(), "ci-wait-test-"));
  roots.push(root);
  const binDir = resolve(root, "bin");
  mkdirSync(binDir);

  const counterFile = resolve(root, "counter");
  const argsFile = resolve(root, "gh-args.log");
  writeFileSync(counterFile, "0");
  writeFileSync(argsFile, "");
  responses.forEach((payload, index) => {
    writeFileSync(
      resolve(root, `response-${index}.json`),
      JSON.stringify(payload),
    );
  });

  const lastIdx = Math.max(responses.length - 1, 0);
  const ghStub = resolve(binDir, "gh");
  writeFileSync(
    ghStub,
    `#!/bin/sh
printf '%s\\n' "$*" >> "${argsFile}"
idx=$(cat "${counterFile}")
next=$((idx + 1))
printf '%s' "$next" > "${counterFile}"
resp="${root}/response-\${idx}.json"
if [ ! -f "$resp" ]; then
  resp="${root}/response-${lastIdx}.json"
fi
cat "$resp"
`,
    { mode: 0o755 },
  );

  const result = spawnSync("python3", ["-I", "-B", scriptPath, ...args], {
    encoding: "utf8",
    timeout: 10000,
    env: {
      ...process.env,
      PATH: `${binDir}${delimiter}${process.env.PATH ?? ""}`,
    },
  });

  const ghArgs = readFileSync(argsFile, "utf8")
    .trim()
    .split("\n")
    .filter(Boolean);
  return { root, result, ghArgs };
}

afterEach(() => {
  for (const root of roots.splice(0))
    rmSync(root, { recursive: true, force: true });
});

describe("ci_wait.py CLI", () => {
  it("exits 0 on green checks with 40-char --expected-head and includes PR metadata", () => {
    const { result, ghArgs } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          baseRefName: "main",
          mergeable: "MERGEABLE",
          mergeStateStatus: "CLEAN",
          isDraft: false,
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/build",
              status: "COMPLETED",
              conclusion: "SUCCESS",
              detailsUrl: "https://github.com/org/repo/actions/runs/1",
            },
          ],
        },
      ],
      ["42", "--expected-head", FULL_HEAD, "--json"],
    );

    expect(result.status).toBe(0);
    expect(ghArgs[0]).toContain(
      "headRefOid,statusCheckRollup,baseRefName,mergeable,mergeStateStatus,isDraft",
    );
    const payload = JSON.parse(result.stdout);
    expect(payload).toEqual({
      state: "green",
      pr: "42",
      head: FULL_HEAD,
      base_ref: "main",
      mergeable: "MERGEABLE",
      merge_state: "CLEAN",
      is_draft: false,
      passed: ["ci/build"],
      pending: [],
      failed: [],
      failed_details: [],
    });
  });

  it("emits PR metadata in plain-text mode when present", () => {
    const { result } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          baseRefName: "main",
          mergeable: "MERGEABLE",
          mergeStateStatus: "CLEAN",
          isDraft: true,
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/build",
              status: "COMPLETED",
              conclusion: "SUCCESS",
            },
          ],
        },
      ],
      ["42", "--expected-head", FULL_HEAD],
    );

    expect(result.status).toBe(0);
    expect(result.stdout).toContain("base_ref=main");
    expect(result.stdout).toContain("mergeable=MERGEABLE");
    expect(result.stdout).toContain("merge_state=CLEAN");
    expect(result.stdout).toContain("is_draft=True");
  });

  it("resolves a 12-char short SHA --expected-head to the full 40-char head and exits 0", () => {
    const shortHead = FULL_HEAD.slice(0, 12).toUpperCase();
    const { result } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/test",
              status: "COMPLETED",
              conclusion: "SUCCESS",
            },
          ],
        },
      ],
      ["42", "--expected-head", shortHead, "--json"],
    );

    expect(result.status).toBe(0);
    const payload = JSON.parse(result.stdout);
    expect(payload.state).toBe("green");
    expect(payload.head).toBe(FULL_HEAD);
  });

  it("binds full 40-char head on first poll and detects head change on subsequent poll", () => {
    const shortHead = FULL_HEAD.slice(0, 12);
    const { result } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/test",
              status: "IN_PROGRESS",
              conclusion: "",
            },
          ],
        },
        {
          headRefOid: OTHER_HEAD,
          statusCheckRollup: [],
        },
      ],
      [
        "42",
        "--expected-head",
        shortHead,
        "--interval",
        "0.01",
        "--timeout",
        "5",
        "--json",
      ],
    );

    expect(result.status).toBe(2);
    const payload = JSON.parse(result.stdout);
    expect(payload).toEqual({
      state: "head-changed",
      expected_head: FULL_HEAD,
      actual_head: OTHER_HEAD,
    });
  });

  it("resolves a 7-char minimum valid --expected-head to the full 40-char head and exits 0", () => {
    const minHead = FULL_HEAD.slice(0, 7);
    const { result } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/test",
              status: "COMPLETED",
              conclusion: "SUCCESS",
            },
          ],
        },
      ],
      ["42", "--expected-head", minHead, "--json"],
    );

    expect(result.status).toBe(0);
    const payload = JSON.parse(result.stdout);
    expect(payload.state).toBe("green");
    expect(payload.head).toBe(FULL_HEAD);
  });

  it("polls through pending to green and handles mixed-case headRefOid across polls", () => {
    const { result, ghArgs } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD.toLowerCase(),
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/test",
              status: "IN_PROGRESS",
              conclusion: "",
            },
          ],
        },
        {
          headRefOid: FULL_HEAD.toUpperCase(),
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/test",
              status: "COMPLETED",
              conclusion: "SUCCESS",
            },
          ],
        },
      ],
      [
        "42",
        "--expected-head",
        FULL_HEAD.slice(0, 12),
        "--interval",
        "0.01",
        "--timeout",
        "5",
        "--json",
      ],
    );

    expect(result.status).toBe(0);
    expect(ghArgs).toHaveLength(2);
    const payload = JSON.parse(result.stdout);
    expect(payload.state).toBe("green");
    expect(payload.passed).toEqual(["ci/test"]);
    expect(payload.head).toBe(FULL_HEAD.toLowerCase());
  });

  it.each([
    "abc123",
    "not-a-hex-sha",
    "a".repeat(41),
    "",
    " a1b2c3d",
    "a1b2c3d\n",
  ])(
    "rejects invalid --expected-head %j with exit code 2 without invoking gh",
    (invalidHead) => {
      const { result, ghArgs } = runCiWait(
        [],
        ["42", "--expected-head", invalidHead, "--json"],
      );

      expect(result.status).toBe(2);
      expect(result.stderr).toContain("expected_head");
      expect(ghArgs).toEqual([]);
    },
  );

  it("exits 2 with head-changed when --expected-head does not match PR head", () => {
    const { result } = runCiWait(
      [
        {
          headRefOid: OTHER_HEAD,
          statusCheckRollup: [],
        },
      ],
      ["42", "--expected-head", FULL_HEAD.slice(0, 12), "--json"],
    );

    expect(result.status).toBe(2);
    const payload = JSON.parse(result.stdout);
    expect(payload).toEqual({
      state: "head-changed",
      expected_head: FULL_HEAD.slice(0, 12),
      actual_head: OTHER_HEAD,
    });
  });

  it("exits 1 on failed checks with failed names and failed_details including detail and url", () => {
    const { result } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/lint",
              status: "COMPLETED",
              conclusion: "SUCCESS",
            },
            {
              __typename: "CheckRun",
              name: "ci/unit",
              status: "COMPLETED",
              conclusion: "FAILURE",
              detailsUrl: "https://github.com/org/repo/actions/runs/99",
            },
            {
              __typename: "StatusContext",
              context: "external/deploy",
              state: "ERROR",
              targetUrl: "https://ci.example.com/builds/7",
            },
            {
              __typename: "CheckRun",
              name: "ci/no-url",
              status: "COMPLETED",
              conclusion: "TIMED_OUT",
            },
          ],
        },
      ],
      ["42", "--expected-head", FULL_HEAD, "--json"],
    );

    expect(result.status).toBe(1);
    const payload = JSON.parse(result.stdout);
    expect(payload.state).toBe("failure");
    expect(payload.passed).toEqual(["ci/lint"]);
    expect(payload.failed).toEqual(["ci/unit", "external/deploy", "ci/no-url"]);
    expect(payload.failed_details).toEqual([
      {
        name: "ci/unit",
        detail: "FAILURE",
        url: "https://github.com/org/repo/actions/runs/99",
      },
      {
        name: "external/deploy",
        detail: "ERROR",
        url: "https://ci.example.com/builds/7",
      },
      {
        name: "ci/no-url",
        detail: "TIMED_OUT",
      },
    ]);
  });

  it("exits 0 on empty statusCheckRollup when --allow-no-checks is set", () => {
    const { result } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: [],
        },
      ],
      ["42", "--expected-head", FULL_HEAD, "--allow-no-checks", "--json"],
    );

    expect(result.status).toBe(0);
    const payload = JSON.parse(result.stdout);
    expect(payload.state).toBe("green");
    expect(payload.passed).toEqual([]);
    expect(payload.pending).toEqual([]);
    expect(payload.failed).toEqual([]);
    expect(payload.failed_details).toEqual([]);
  });

  it("exits 3 with checks-not-registered on empty statusCheckRollup without --allow-no-checks and --timeout 0", () => {
    const { result } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: [],
        },
      ],
      ["42", "--expected-head", FULL_HEAD, "--timeout", "0", "--json"],
    );

    expect(result.status).toBe(3);
    const payload = JSON.parse(result.stdout);
    expect(payload.state).toBe("timeout");
    expect(payload.pending).toEqual(["checks-not-registered"]);
    expect(payload.timeout_seconds).toBe(0);
  });

  it("treats null statusCheckRollup as empty with --allow-no-checks (exit 0) and without it (exit 3 timeout)", () => {
    const allowed = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: null,
        },
      ],
      ["42", "--expected-head", FULL_HEAD, "--allow-no-checks", "--json"],
    );

    expect(allowed.result.status).toBe(0);
    const allowedPayload = JSON.parse(allowed.result.stdout);
    expect(allowedPayload.state).toBe("green");
    expect(allowedPayload.passed).toEqual([]);
    expect(allowedPayload.failed_details).toEqual([]);

    const timedOut = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: null,
        },
      ],
      ["42", "--expected-head", FULL_HEAD, "--timeout", "0", "--json"],
    );

    expect(timedOut.result.status).toBe(3);
    const timedOutPayload = JSON.parse(timedOut.result.stdout);
    expect(timedOutPayload.state).toBe("timeout");
    expect(timedOutPayload.pending).toEqual(["checks-not-registered"]);
  });

  it("emits failed_detail lines in plain-text mode on failure", () => {
    const { result } = runCiWait(
      [
        {
          headRefOid: FULL_HEAD,
          statusCheckRollup: [
            {
              __typename: "CheckRun",
              name: "ci/unit",
              status: "COMPLETED",
              conclusion: "FAILURE",
              detailsUrl: "https://github.com/org/repo/actions/runs/99",
            },
            {
              __typename: "CheckRun",
              name: "ci/no-url",
              status: "COMPLETED",
              conclusion: "TIMED_OUT",
            },
          ],
        },
      ],
      ["42", "--expected-head", FULL_HEAD],
    );

    expect(result.status).toBe(1);
    expect(result.stdout).toContain("failed=ci/unit,ci/no-url");
    expect(result.stdout).toContain(
      "failed_detail=ci/unit:FAILURE (https://github.com/org/repo/actions/runs/99)",
    );
    expect(result.stdout).toContain("failed_detail=ci/no-url:TIMED_OUT");
  });
});
