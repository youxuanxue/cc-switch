#!/usr/bin/env node
import { execFileSync, spawnSync } from "node:child_process";

function parseArgs(args) {
  const options = {
    base: process.env.UPSTREAM_MERGE_BASE || "origin/main",
    upstream: process.env.UPSTREAM_MERGE_UPSTREAM || "upstream/main",
    head: process.env.UPSTREAM_MERGE_HEAD || "HEAD",
  };

  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i];
    if (!["--base", "--upstream", "--head"].includes(arg)) {
      throw new Error(`Unknown argument: ${arg}`);
    }
    const value = args[++i];
    if (!value || value.startsWith("-")) {
      throw new Error(`Missing ref value for ${arg}`);
    }
    options[arg.slice(2)] = value;
  }

  return options;
}

function git(...args) {
  return execFileSync("git", args, { encoding: "utf8" });
}

function resolveCommit(ref) {
  return git("rev-parse", "--verify", "--end-of-options", `${ref}^{commit}`).trim();
}

const options = parseArgs(process.argv.slice(2));

const base = resolveCommit(options.base);
const upstream = resolveCommit(options.upstream);
const head = resolveCommit(options.head);
const mergeBase = git("merge-base", base, upstream).trim();

const dryRun = spawnSync(
  "git",
  ["merge-tree", "--write-tree", base, upstream],
  {
    encoding: "utf8",
  },
);

if (dryRun.error) {
  throw dryRun.error;
}
if (dryRun.status !== 0 && dryRun.status !== 1) {
  throw new Error(dryRun.stderr || `merge-tree failed with exit code: ${dryRun.status}`);
}

const commits = git("log", "--oneline", `${base}..${head}`, "--")
  .split("\n")
  .filter(Boolean);

const deletedForkFiles = git(
  "diff",
  "--name-only",
  "-z",
  "--no-renames",
  "--diff-filter=D",
  mergeBase,
  base,
  "--",
)
  .split("\0")
  .filter(Boolean);

// No rename inference: removed test paths remain visible after moves.
// NUL-delimited records preserve tabs/newlines in paths.
function changedFiles(from, to) {
  const records = git("diff", "--name-status", "-z", "--no-renames", from, to, "--")
    .split("\0");
  const changes = [];
  for (let i = 0; i < records.length - 1; i += 2) {
    changes.push({ status: records[i], path: records[i + 1] });
  }
  return changes;
}

const forkDelta = new Set(changedFiles(mergeBase, base).map(({ path }) => path));
const changes = changedFiles(base, head);
const forkFilesChanged = changes.filter(({ path }) => forkDelta.has(path));
// Candidates only. In-source tests and unconventional gates still appear in
// `changes` and `forkFilesChanged`; path matching cannot prove coverage.
const validationChanges = changes.filter(({ path }) =>
  /(^|\/)(tests?|__tests__|specs?|e2e|\.testing|\.github)(\/|$)|(^|\/)(test_[^/]*|[^/]*[._-](test|spec)([._-][^/]*)?|[^/]*preflight[^/]*|check[-_][^/]*|[^/]*(vitest|playwright|jest|pytest)[^/]*)$/i.test(path),
);

console.log(
  JSON.stringify(
    {
      base,
      upstream,
      head,
      mergeBase,
      upstreamCommitCount: Number(
        git("rev-list", "--count", `${base}..${upstream}`),
      ),
      forkCommitCount: Number(
        git("rev-list", "--count", `${upstream}..${base}`),
      ),
      commits,
      deletedForkFiles,
      changes,
      forkFilesChanged,
      validationChanges,
      dryRun: {
        conflicts: dryRun.status === 1,
        output: dryRun.stdout.trim(),
      },
    },
    null,
    2,
  ),
);
