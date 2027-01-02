import { describe, expect, it } from "vitest";
import {
  INACTIVE_CLEANUP_COOLDOWN_MS,
  MS_PER_DAY,
  excludeLiveSessions,
  getSessionActivityAt,
  getSessionLiveKey,
  normalizeStaleCleanupDays,
  sessionMessageSourcePath,
  summarizeCleanupCandidates,
  summarizeStaleCleanup,
} from "@/components/sessions/sessionCapabilities";
import type { SessionMeta } from "@/types";

const NOW = 1_700_000_000_000;

const session = (
  overrides: Partial<SessionMeta> & Pick<SessionMeta, "sessionId">,
): SessionMeta => ({
  providerId: "codex",
  ...overrides,
});

describe("session message source path", () => {
  it("only previews Cursor transcripts from store.db", () => {
    expect(
      sessionMessageSourcePath({
        providerId: "cursor",
        sessionId: "11111111-1111-4111-8111-111111111111",
        sourcePath:
          "/Users/me/.cursor/chats/workspace/11111111-1111-4111-8111-111111111111/store.db",
      }),
    ).toBe(
      "/Users/me/.cursor/chats/workspace/11111111-1111-4111-8111-111111111111/store.db",
    );
    expect(
      sessionMessageSourcePath({
        providerId: "cursor",
        sessionId: "11111111-1111-4111-8111-111111111111",
        sourcePath:
          "/Users/me/.cursor/chats/workspace/11111111-1111-4111-8111-111111111111/meta.json",
      }),
    ).toBeUndefined();
    expect(
      sessionMessageSourcePath({
        providerId: "codex",
        sessionId: "codex-1",
        sourcePath: "/tmp/session.jsonl",
      }),
    ).toBe("/tmp/session.jsonl");
  });
});

describe("stale session cleanup", () => {
  it("selects stale deletable sessions and uses createdAt when lastActiveAt is missing", () => {
    const sessions = [
      session({
        sessionId: "stale-active",
        sourcePath: "/tmp/stale.jsonl",
        lastActiveAt: NOW - 31 * MS_PER_DAY,
      }),
      session({
        sessionId: "stale-created",
        sourcePath: "/tmp/created.jsonl",
        createdAt: NOW - 40 * MS_PER_DAY,
      }),
      session({
        sessionId: "fresh",
        sourcePath: "/tmp/fresh.jsonl",
        lastActiveAt: NOW - MS_PER_DAY,
      }),
    ];

    const { targets, skipped } = summarizeStaleCleanup(sessions, 30, NOW);

    expect(targets.map((item) => item.sessionId)).toEqual([
      "stale-active",
      "stale-created",
    ]);
    expect(skipped).toBe(0);
    expect(getSessionActivityAt(sessions[1])).toBe(NOW - 40 * MS_PER_DAY);
  });

  it("includes stale Cursor Agent CLI chats and skips missing timestamps or source paths", () => {
    const sessions = [
      session({
        providerId: "cursor",
        sessionId: "11111111-1111-4111-8111-111111111111",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
        sourcePath:
          "/Users/me/.cursor/chats/workspace/11111111-1111-4111-8111-111111111111/store.db",
      }),
      session({
        providerId: "cursor",
        sessionId: "not-a-uuid",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
        sourcePath: "/tmp/must-not-delete.jsonl",
      }),
      session({
        sessionId: "no-timestamp",
        sourcePath: "/tmp/no-time.jsonl",
      }),
      session({
        sessionId: "no-source",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
      }),
    ];

    const { targets, skipped } = summarizeStaleCleanup(sessions, 30, NOW);

    expect(targets.map((item) => item.sessionId)).toEqual([
      "11111111-1111-4111-8111-111111111111",
    ]);
    expect(skipped).toBe(2);
  });

  it("rejects invalid day counts instead of guessing a cutoff", () => {
    const sessions = [
      session({
        sessionId: "stale",
        sourcePath: "/tmp/stale.jsonl",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
      }),
    ];

    expect(normalizeStaleCleanupDays(0)).toBeNull();
    expect(normalizeStaleCleanupDays(1.5)).toBeNull();
    expect(normalizeStaleCleanupDays(3651)).toBeNull();
    expect(summarizeStaleCleanup(sessions, 0, NOW)).toEqual({
      targets: [],
      skipped: 0,
    });
    expect(summarizeStaleCleanup(sessions, 1.5, NOW)).toEqual({
      targets: [],
      skipped: 0,
    });
  });
});

describe("native-only session deletion", () => {
  it.each(["inactive", "stale"] as const)(
    "skips native-only sessions in %s cleanup",
    (mode) => {
      const metadata = {
        sessionId: "exported",
        sourcePath: "/tmp/transcript.jsonl",
        lastActiveAt: NOW - 31 * MS_PER_DAY,
      };
      const deletable = session(metadata);
      const nativeOnly = ["agy", "mcode", "dsh"].map((providerId) =>
        session({ ...metadata, providerId }),
      );
      expect(
        summarizeCleanupCandidates([deletable, ...nativeOnly], mode, 30, NOW),
      ).toEqual({
        candidates: [deletable],
        skippedNotDeletable: nativeOnly.length,
        skippedRecent: 0,
      });
    },
  );
});

describe("inactive session cleanup", () => {
  it("selects all deletable sessions in inactive mode", () => {
    const sessions = [
      session({
        sessionId: "old",
        sourcePath: "/tmp/old.jsonl",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
      }),
      session({
        sessionId: "fresh",
        sourcePath: "/tmp/fresh.jsonl",
        lastActiveAt: NOW - MS_PER_DAY,
      }),
      session({
        sessionId: "no-source",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
      }),
    ];

    const { candidates, skippedNotDeletable } = summarizeCleanupCandidates(
      sessions,
      "inactive",
      30,
      NOW,
    );

    expect(candidates.map((item) => item.sessionId)).toEqual(["old", "fresh"]);
    expect(skippedNotDeletable).toBe(1);
  });

  it("excludes live sessions from cleanup targets", () => {
    const sessions = [
      session({ sessionId: "idle", sourcePath: "/tmp/idle.jsonl" }),
      session({ sessionId: "live", sourcePath: "/tmp/live.jsonl" }),
    ];
    const liveKeys = new Set([getSessionLiveKey(sessions[1])]);

    const { targets, skippedLive } = excludeLiveSessions(sessions, liveKeys);

    expect(targets.map((item) => item.sessionId)).toEqual(["idle"]);
    expect(skippedLive).toBe(1);
  });

  it.each(["stale", "inactive"] as const)(
    "includes archived Antigravity Desktop and CLI transcripts in %s cleanup while skipping unarchived Desktop, IDE/ACP, and live ones",
    (mode) => {
      const log = ".system_generated/logs/transcript_full.jsonl";
      const desktopIdle = session({
        providerId: "agy",
        sessionId: "desk-idle",
        sourcePath: `/Users/me/.gemini/antigravity/brain/desk-idle/${log}`,
        lastActiveAt: NOW - 40 * MS_PER_DAY,
        archived: true,
      });
      const desktopUnarchived = session({
        providerId: "agy",
        sessionId: "desk-unarchived",
        sourcePath: `/Users/me/.gemini/antigravity/brain/desk-unarchived/${log}`,
        lastActiveAt: NOW - 40 * MS_PER_DAY,
        archived: false,
      });
      const desktopLive = session({
        providerId: "agy",
        sessionId: "desk-live",
        sourcePath: `/Users/me/.gemini/antigravity/brain/desk-live/${log}`,
        lastActiveAt: NOW - 40 * MS_PER_DAY,
        archived: true,
      });
      const cliIdle = session({
        providerId: "agy",
        sessionId: "cli-idle",
        sourcePath: `/Users/me/.gemini/antigravity-cli/brain/cli-idle/${log}`,
        lastActiveAt: NOW - 40 * MS_PER_DAY,
      });
      const ideOnly = session({
        providerId: "agy",
        sessionId: "ide-1",
        sourcePath: `/Users/me/.gemini/antigravity-ide/brain/ide-1/${log}`,
        lastActiveAt: NOW - 40 * MS_PER_DAY,
        archived: true,
      });

      const { candidates, skippedNotDeletable } = summarizeCleanupCandidates(
        [desktopIdle, desktopUnarchived, desktopLive, cliIdle, ideOnly],
        mode,
        30,
        NOW,
      );
      expect(candidates.map((item) => item.sessionId)).toEqual([
        "desk-idle",
        "desk-live",
        "cli-idle",
      ]);
      expect(skippedNotDeletable).toBe(2);

      const { targets, skippedLive } = excludeLiveSessions(
        candidates,
        new Set([getSessionLiveKey(desktopLive)]),
      );
      expect(targets.map((item) => item.sessionId)).toEqual([
        "desk-idle",
        "cli-idle",
      ]);
      expect(skippedLive).toBe(1);
    },
  );

  it.each(["stale", "inactive"] as const)(
    "includes archived WorkBuddy and idle CodeBuddy sessions in %s cleanup while skipping unarchived WorkBuddy and live ones",
    (mode) => {
      const wbArchived = session({
        providerId: "workbuddy",
        sessionId: "wb-arch",
        sourcePath: "/Users/me/.workbuddy/projects/p/wb-arch.jsonl",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
        archived: true,
      });
      const wbUnarchived = session({
        providerId: "workbuddy",
        sessionId: "wb-open",
        sourcePath: "/Users/me/.workbuddy/projects/p/wb-open.jsonl",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
        archived: false,
      });
      const cbIdle = session({
        providerId: "codebuddy",
        sessionId: "cb-idle",
        sourcePath: "/Users/me/.codebuddy/projects/p/cb-idle.jsonl",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
      });
      const cbLive = session({
        providerId: "codebuddy",
        sessionId: "cb-live",
        sourcePath: "/Users/me/.codebuddy/projects/p/cb-live.jsonl",
        lastActiveAt: NOW - 40 * MS_PER_DAY,
      });

      const { candidates, skippedNotDeletable } = summarizeCleanupCandidates(
        [wbArchived, wbUnarchived, cbIdle, cbLive],
        mode,
        30,
        NOW,
      );
      expect(candidates.map((item) => item.sessionId)).toEqual([
        "wb-arch",
        "cb-idle",
        "cb-live",
      ]);
      expect(skippedNotDeletable).toBe(1);

      const { targets, skippedLive } = excludeLiveSessions(
        candidates,
        new Set([getSessionLiveKey(cbLive)]),
      );
      expect(targets.map((item) => item.sessionId)).toEqual([
        "wb-arch",
        "cb-idle",
      ]);
      expect(skippedLive).toBe(1);
    },
  );

  it("protects recently active deletable sessions in inactive mode when inactiveCooldownMs is set", () => {
    const recent = session({
      sessionId: "just-ended",
      sourcePath: "/tmp/just-ended.jsonl",
      lastActiveAt: NOW - 10 * 60 * 1000,
    });
    const older = session({
      sessionId: "two-hours-ago",
      sourcePath: "/tmp/older.jsonl",
      lastActiveAt: NOW - 2 * INACTIVE_CLEANUP_COOLDOWN_MS,
    });
    const nonDeletable = session({
      sessionId: "no-source",
      lastActiveAt: NOW - 5 * 60 * 1000,
    });

    const protectedResult = summarizeCleanupCandidates(
      [recent, older, nonDeletable],
      "inactive",
      30,
      NOW,
      { inactiveCooldownMs: INACTIVE_CLEANUP_COOLDOWN_MS },
    );
    expect(protectedResult.candidates.map((s) => s.sessionId)).toEqual([
      "two-hours-ago",
    ]);
    expect(protectedResult.skippedRecent).toBe(1);
    expect(protectedResult.skippedNotDeletable).toBe(1);

    const unprotectedResult = summarizeCleanupCandidates(
      [recent, older, nonDeletable],
      "inactive",
      30,
      NOW,
      { inactiveCooldownMs: 0 },
    );
    expect(unprotectedResult.candidates.map((s) => s.sessionId)).toEqual([
      "just-ended",
      "two-hours-ago",
    ]);
    expect(unprotectedResult.skippedRecent).toBe(0);
    expect(unprotectedResult.skippedNotDeletable).toBe(1);
  });
});
