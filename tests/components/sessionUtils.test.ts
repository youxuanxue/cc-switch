import { describe, expect, it, vi } from "vitest";
import {
  buildCdResumeCommand,
  buildKnownRepoDirs,
  extractCodexPromptPreview,
  extractCursorDisplayContent,
  formatMessageTime,
  formatSessionMessagePreview,
  getSessionLastText,
  getSessionResumeI18nKeys,
  getSessionTimeBucket,
  groupSessionsByProject,
  groupSessionsByProviderAndDirectory,
  groupSessionsByTime,
  isArchivedSession,
  resolveWtsProjectIdentity,
  shouldHideCodexMessageFromToc,
  shouldHideCursorMessageFromToc,
} from "@/components/sessions/utils";
import {
  isSessionBulkDeletable,
  isSessionDeletable,
  nativeSessionDeleteHint,
  summarizeCleanupCandidates,
} from "@/components/sessions/sessionCapabilities";
import type { SessionMeta } from "@/types";

// 直接替换 @/lib/platform 的 mock 在 utils.ts 的模块图里不生效（vite-node 对
// 该文件的导入走了带版本号的实例），改而桩掉 navigator：platform.ts 的
// isWindows() 在调用时读取 userAgent，任何宿主机上结果都确定。
const stubUserAgent = (userAgent: string) =>
  vi.stubGlobal("navigator", { userAgent });

describe("session utils", () => {
  it("extracts Codex VS Code prompts after the request marker", () => {
    const content = [
      "# Context from my IDE setup:",
      "",
      "## Active file: src/main.ts",
      "",
      "## My request for Codex:",
      "Fix the session title preview",
    ].join("\n");

    expect(extractCodexPromptPreview(content)).toBe(
      "Fix the session title preview",
    );
  });

  it("extracts inline Codex VS Code prompts", () => {
    const content = [
      "# Context from my IDE setup:",
      "",
      "## My request for Codex: Fix the TOC preview",
    ].join("\n");

    expect(extractCodexPromptPreview(content)).toBe("Fix the TOC preview");
  });

  it("ignores marker mentions before the Codex request heading", () => {
    const content = [
      "# Context from my IDE setup:",
      "",
      "## Active selection:",
      "My request for Codex: not the prompt",
      "",
      "## My request for Codex:",
      "Use the real request heading",
    ].join("\n");

    expect(extractCodexPromptPreview(content)).toBe(
      "Use the real request heading",
    );
  });

  it("uses the last request heading when the selection contains one", () => {
    const content = [
      "# Context from my IDE setup:",
      "",
      "## Active selection: docs/codex-format.md:10-14",
      "## My request for Codex:",
      "selected document content, not the real request",
      "",
      "## My request for Codex:",
      "the real injected request",
    ].join("\n");

    expect(extractCodexPromptPreview(content)).toBe(
      "the real injected request",
    );
  });

  // Known limitation: the IDE marker is matched purely by text, so a
  // "## My request for Codex:" line inside the real request body is treated as
  // a new boundary and only the trailing part is kept. Pinning this documents
  // the best-effort behavior; fully fixing it needs structured IDE section data
  // that the Codex VS Code context does not provide.
  it("keeps only the trailing part when the request body repeats the heading", () => {
    const content = [
      "# Context from my IDE setup:",
      "",
      "## Active file: foo.ts",
      "",
      "## My request for Codex:",
      "Document the format, for example:",
      "## My request for Codex:",
      "and the rest follows.",
    ].join("\n");

    expect(extractCodexPromptPreview(content)).toBe("and the rest follows.");
  });

  it("does not extract from ordinary messages that mention the marker", () => {
    const content = "Please explain the phrase My request for Codex.";

    expect(extractCodexPromptPreview(content)).toBe(content);
  });

  it("hides Cursor user_info envelopes from the TOC", () => {
    expect(
      shouldHideCursorMessageFromToc(
        "<user_info>\nOS Version: darwin\n</user_info>",
      ),
    ).toBe(true);
    expect(shouldHideCursorMessageFromToc("continue the cursor task")).toBe(
      false,
    );
  });

  it("extracts Cursor user_query and hides summary envelopes", () => {
    expect(
      extractCursorDisplayContent(
        "<timestamp>Saturday Aug 29, 2026, 7:54 PM</timestamp>\n<user_query>把 Cursor 做成和其他会话一样能翻对话记录</user_query>",
      ),
    ).toBe("把 Cursor 做成和其他会话一样能翻对话记录");
    expect(
      shouldHideCursorMessageFromToc(
        "<timestamp>Saturday Aug 29, 2026, 8:12 PM</timestamp>\n<user_query>Your conversation was summarized due to context constraints.</user_query>",
      ),
    ).toBe(true);
    expect(
      extractCursorDisplayContent(
        "<user_info>\nOS Version: darwin\n</user_info>\n<git_status>\nM file\n</git_status>",
      ),
    ).toBe("");
  });

  it("hides Codex context messages without user prompts from the TOC", () => {
    expect(
      shouldHideCodexMessageFromToc("# AGENTS.md instructions for F:/project"),
    ).toBe(true);
    expect(
      shouldHideCodexMessageFromToc(
        "<environment_context>\n<cwd>F:/project</cwd>",
      ),
    ).toBe(true);
    expect(shouldHideCodexMessageFromToc("# Context from my IDE setup:")).toBe(
      true,
    );
    expect(
      shouldHideCodexMessageFromToc(
        "# Context from my IDE setup:\n\n## My request for Codex:\nFix it",
      ),
    ).toBe(false);
  });

  it("formats message previews with truncation", () => {
    expect(formatSessionMessagePreview("short message")).toBe("short message");
    expect(formatSessionMessagePreview("a".repeat(51))).toBe(
      `${"a".repeat(50)}...`,
    );
  });

  it("lets Antigravity CLI and archived Desktop sessions be deleted while keeping unarchived Desktop, IDE, ACP, and index-only ones protected", () => {
    const agy = (sourcePath?: string, archived?: boolean): SessionMeta => ({
      providerId: "agy",
      sessionId: "aaa-1",
      sourcePath,
      archived,
    });
    const log = ".system_generated/logs/transcript_full.jsonl";
    const cli = agy(`/home/u/.gemini/antigravity-cli/brain/aaa-1/${log}`);
    const keyCard = agy(
      `C:\\Users\\u\\.cc-switch\\agy\\p\\antigravity-cli\\brain\\aaa-1\\${log}`,
    );
    const desktopArchived = agy(
      `/home/u/.gemini/antigravity/brain/aaa-1/${log}`,
      true,
    );
    const desktopWinArchived = agy(
      `C:\\Users\\u\\.gemini\\antigravity\\brain\\aaa-1\\${log}`,
      true,
    );
    const desktopUnarchived = agy(
      `/home/u/.gemini/antigravity/brain/aaa-1/${log}`,
      false,
    );
    const desktopUnknownArchive = agy(
      `/home/u/.gemini/antigravity/brain/aaa-1/${log}`,
    );
    const ide = agy(`/home/u/.gemini/antigravity-ide/brain/aaa-1/${log}`, true);
    const acp = agy(`/home/u/.gemini/antigravity-acp/brain/aaa-1/${log}`, true);
    const t3Acp = agy(
      `/home/u/.t3/userdata/providers/antigravity/abc123/antigravity-acp/brain/aaa-1/${log}`,
      true,
    );
    const t3AcpWin = agy(
      `C:\\Users\\u\\.t3\\userdata\\providers\\antigravity\\abc123\\antigravity-acp\\brain\\aaa-1\\${log}`,
      true,
    );
    const orcaWin = agy(
      `C:\\Users\\u\\AppData\\Roaming\\orca\\agy-sessions\\0123456789abcdef0123456789abcdef\\brain\\aaa-1\\${log}`,
      true,
    );
    const indexOnly = agy(undefined, true);

    for (const session of [cli, keyCard, desktopArchived, desktopWinArchived]) {
      expect(isSessionDeletable(session)).toBe(true);
      expect(isSessionBulkDeletable(session)).toBe(true);
      expect(nativeSessionDeleteHint(session)).toBeUndefined();
    }
    for (const session of [desktopUnarchived, desktopUnknownArchive]) {
      expect(isSessionDeletable(session)).toBe(false);
      expect(isSessionBulkDeletable(session)).toBe(false);
      expect(nativeSessionDeleteHint(session)).toBe(
        "sessionManager.agyUnarchivedDeleteHint",
      );
    }
    for (const session of [
      { ...cli, sessionId: "different-conversation" },
      agy("/tmp/antigravity-cli/brain/aaa-1/not-a-transcript"),
      ide,
      acp,
      t3Acp,
      t3AcpWin,
      orcaWin,
      indexOnly,
    ]) {
      expect(isSessionDeletable(session)).toBe(false);
      expect(isSessionBulkDeletable(session)).toBe(false);
      expect(nativeSessionDeleteHint(session)).toBe(
        "sessionManager.agyDeleteHint",
      );
    }
    expect(
      isSessionDeletable({
        providerId: "copilot",
        sessionId: "s",
        sourcePath: "/x",
      }),
    ).toBe(false);
    // 后端拒绝删除 ZCode 会话（历史和用量记录在它自己的 db.sqlite 里）
    const zcode = {
      providerId: "zcode",
      sessionId: "s",
      sourcePath: "zcode:s",
    };
    expect(isSessionDeletable(zcode)).toBe(false);
    expect(nativeSessionDeleteHint(zcode)).toBe(
      "sessionManager.zcodeDeleteHint",
    );
    // OpenClaw：数据库里的会话只能在 OpenClaw 删，旧版 JSONL 会话仍可在这里删
    const openclaw = (sourcePath: string) => ({
      providerId: "openclaw",
      sessionId: "s",
      sourcePath,
    });
    const stored = openclaw(
      "openclaw-sqlite:/home/u/.openclaw/agents/main/agent/openclaw-agent.sqlite:s",
    );
    expect(isSessionDeletable(stored)).toBe(false);
    expect(nativeSessionDeleteHint(stored)).toBe(
      "sessionManager.openclawDeleteHint",
    );
    expect(
      isSessionDeletable(
        openclaw("/home/u/.openclaw/agents/main/sessions/s.jsonl"),
      ),
    ).toBe(true);
  });

  it("lets CodeBuddy CLI and archived WorkBuddy sessions be deleted while protecting unarchived WorkBuddy and invalid paths", () => {
    const wbArchived: SessionMeta = {
      providerId: "workbuddy",
      sessionId: "wb-1",
      sourcePath: "/home/u/.workbuddy/projects/proj/wb-1.jsonl",
      archived: true,
    };
    const wbAiArchived: SessionMeta = {
      providerId: "workbuddy",
      sessionId: "wb-2",
      sourcePath: "C:\\Users\\u\\.workbuddy-ai\\projects\\proj\\wb-2.jsonl",
      archived: true,
    };
    const wbUnarchived: SessionMeta = {
      providerId: "workbuddy",
      sessionId: "wb-3",
      sourcePath: "/home/u/.workbuddy/projects/proj/wb-3.jsonl",
      archived: false,
    };
    const wbBadPath: SessionMeta = {
      providerId: "workbuddy",
      sessionId: "wb-4",
      sourcePath: "/tmp/wb-4.jsonl",
      archived: true,
    };
    const cbValid: SessionMeta = {
      providerId: "codebuddy",
      sessionId: "cb-1",
      sourcePath: "/home/u/.codebuddy/projects/proj/cb-1.jsonl",
    };
    const cbInvalid: SessionMeta = {
      providerId: "codebuddy",
      sessionId: "cb-2",
      sourcePath: "/tmp/cb-2.txt",
    };

    for (const s of [wbArchived, wbAiArchived, cbValid]) {
      expect(isSessionDeletable(s)).toBe(true);
      expect(isSessionBulkDeletable(s)).toBe(true);
      expect(nativeSessionDeleteHint(s)).toBeUndefined();
    }
    expect(isSessionDeletable(wbUnarchived)).toBe(false);
    expect(nativeSessionDeleteHint(wbUnarchived)).toBe(
      "sessionManager.workbuddyUnarchivedDeleteHint",
    );
    expect(isSessionDeletable(wbBadPath)).toBe(false);
    expect(nativeSessionDeleteHint(wbBadPath)).toBe(
      "workbuddy.deleteSessionHint",
    );
    expect(isSessionDeletable(cbInvalid)).toBe(false);
    expect(nativeSessionDeleteHint(cbInvalid)).toBe(
      "sessionManager.codebuddyDeleteHint",
    );

    expect(
      resolveWtsProjectIdentity(
        "/Users/me/Codes/cc-switch/.codebuddy/worktrees/feat-a",
      ),
    ).toEqual({
      key: "/Users/me/Codes/cc-switch",
      canonicalDir: "/Users/me/Codes/cc-switch",
      label: "cc-switch",
      worktreeSlug: "feat-a",
    });
  });

  it.each(["stale", "inactive"] as const)(
    "excludes native-only sessions while including Antigravity, CodeBuddy, and archived WorkBuddy in %s cleanup",
    (mode) => {
      const native = ["copilot", "zcode", "qoder", "mcode", "dsh"].map(
        (providerId) => ({
          providerId,
          sessionId: "s",
          sourcePath: "/tmp/session",
          lastActiveAt: 1,
        }),
      );
      for (const session of native) {
        expect(isSessionDeletable(session)).toBe(false);
        expect(nativeSessionDeleteHint(session)).toMatch(/delete/i);
      }
      const cli = {
        providerId: "agy",
        sessionId: "s",
        sourcePath:
          "/tmp/antigravity-cli/brain/s/.system_generated/logs/transcript_full.jsonl",
        lastActiveAt: 1,
      };
      const desktop = {
        providerId: "agy",
        sessionId: "d",
        sourcePath:
          "/tmp/antigravity/brain/d/.system_generated/logs/transcript_full.jsonl",
        lastActiveAt: 1,
        archived: true,
      };
      const desktopUnarchived = {
        providerId: "agy",
        sessionId: "du",
        sourcePath:
          "/tmp/antigravity/brain/du/.system_generated/logs/transcript_full.jsonl",
        lastActiveAt: 1,
        archived: false,
      };
      const ide = {
        providerId: "agy",
        sessionId: "i",
        sourcePath:
          "/tmp/antigravity-ide/brain/i/.system_generated/logs/transcript_full.jsonl",
        lastActiveAt: 1,
        archived: true,
      };
      const wbArchived = {
        providerId: "workbuddy",
        sessionId: "wb-a",
        sourcePath: "/home/u/.workbuddy/projects/p/wb-a.jsonl",
        lastActiveAt: 1,
        archived: true,
      };
      const wbUnarchived = {
        providerId: "workbuddy",
        sessionId: "wb-u",
        sourcePath: "/home/u/.workbuddy/projects/p/wb-u.jsonl",
        lastActiveAt: 1,
        archived: false,
      };
      const cbIdle = {
        providerId: "codebuddy",
        sessionId: "cb-1",
        sourcePath: "/home/u/.codebuddy/projects/p/cb-1.jsonl",
        lastActiveAt: 1,
      };
      const codex = {
        providerId: "codex",
        sessionId: "available",
        sourcePath: "/tmp/available.jsonl",
        lastActiveAt: 1,
      };
      expect(
        summarizeCleanupCandidates(
          [
            ...native,
            cli,
            desktop,
            desktopUnarchived,
            ide,
            wbArchived,
            wbUnarchived,
            cbIdle,
            codex,
          ],
          mode,
          1,
        ),
      ).toEqual({
        candidates: [cli, desktop, wbArchived, cbIdle, codex],
        skippedNotDeletable: native.length + 3,
        skippedRecent: 0,
      });
    },
  );

  it("groups sessions by project directory, newest group first and unknown last", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "codex",
        sessionId: "unknown",
        projectDir: "  ",
        lastActiveAt: 50,
      },
      {
        providerId: "codex",
        sessionId: "app-new",
        projectDir: "/workspace/app",
        lastActiveAt: 30,
      },
      {
        providerId: "claude",
        sessionId: "docs",
        projectDir: "/workspace/docs",
        lastActiveAt: 40,
      },
      {
        providerId: "claude",
        sessionId: "app-old",
        projectDir: "/workspace/app",
        lastActiveAt: 10,
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录", {
      codexChatsLabel: "Codex 聊天",
    });

    expect(groups.map((group) => group.label)).toEqual([
      "未知目录",
      "app",
      "docs",
    ]);
    expect(groups[0].projectDir).toBeNull();
    expect(groups[1].sessions.map((session) => session.sessionId)).toEqual([
      "app-new",
      "app-old",
    ]);
    expect(groups[2].projectDir).toBe("/workspace/docs");
  });

  it("merges Windows project dirs that differ only in case or separators", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "claude",
        sessionId: "upper",
        projectDir: "D:\\projects\\demo",
        lastActiveAt: 30,
      },
      {
        providerId: "claude",
        sessionId: "lower",
        projectDir: "d:\\Projects\\demo\\",
        lastActiveAt: 20,
      },
      {
        providerId: "codex",
        sessionId: "slash",
        projectDir: "d:/projects/demo",
        lastActiveAt: 10,
      },
      {
        providerId: "claude",
        sessionId: "posix-a",
        projectDir: "/work/App",
        lastActiveAt: 5,
      },
      {
        providerId: "claude",
        sessionId: "posix-b",
        projectDir: "/work/app/",
        lastActiveAt: 4,
      },
      {
        providerId: "claude",
        sessionId: "posix-c",
        projectDir: "/work/app",
        lastActiveAt: 3,
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录", {
      codexChatsLabel: "Codex 聊天",
    });

    expect(
      groups.map((group) => [
        group.projectDir,
        group.sessions.map((session) => session.sessionId),
      ]),
    ).toEqual([
      ["D:\\projects\\demo", ["upper", "lower", "slash"]],
      ["/work/App", ["posix-a"]],
      ["/work/app", ["posix-b", "posix-c"]],
    ]);
  });

  it("folds Codex desktop project-less chats into one group", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "codex",
        sessionId: "win-a",
        projectDir: "C:\\Users\\me\\Documents\\Codex\\2026-11-10\\x20",
        lastActiveAt: 40,
      },
      {
        providerId: "codex",
        sessionId: "project",
        projectDir: "C:\\work\\app",
        lastActiveAt: 30,
      },
      {
        providerId: "codex",
        sessionId: "win-b",
        projectDir: "c:/users/me/documents/Codex/2026-10-30/wo-d/",
        lastActiveAt: 20,
      },
      {
        providerId: "codex",
        sessionId: "mac",
        projectDir: "/Users/me/Documents/Codex/2026-09-20/s",
        lastActiveAt: 10,
      },
      {
        providerId: "codex",
        sessionId: "nested",
        projectDir: "/Users/me/Documents/Codex/2026-09-20/s/work",
        lastActiveAt: 5,
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录", {
      codexChatsLabel: "Codex 聊天",
    });

    expect(
      groups.map((group) => [
        group.label,
        group.projectDir,
        group.sessions.map((session) => session.sessionId),
      ]),
    ).toEqual([
      ["Codex 聊天", "C:\\Users\\me\\Documents\\Codex", ["win-a", "win-b"]],
      ["app", "C:\\work\\app", ["project"]],
      ["Codex 聊天", "/Users/me/Documents/Codex", ["mac"]],
      ["work", "/Users/me/Documents/Codex/2026-09-20/s/work", ["nested"]],
    ]);
  });

  it("buckets sessions into today / yesterday / this week / earlier", () => {
    // 2026-10-01 is a Thursday; the week starts on Monday 2026-09-28
    const now = new Date(2026, 9, 1, 8, 15).getTime();
    const at = (day: number, hour = 12) =>
      new Date(2026, 8, day, hour).getTime();
    const sessions: SessionMeta[] = [
      { providerId: "claude", sessionId: "a", lastActiveAt: now - 60000 },
      { providerId: "claude", sessionId: "b", lastActiveAt: at(30) },
      { providerId: "claude", sessionId: "c", lastActiveAt: at(28, 9) },
      { providerId: "claude", sessionId: "d", lastActiveAt: at(27) },
    ];

    expect(getSessionTimeBucket(at(28, 0), now)).toBe("thisWeek");
    expect(
      groupSessionsByTime(sessions, now).map((group) => [
        group.bucket,
        group.sessions.map((session) => session.sessionId),
      ]),
    ).toEqual([
      ["today", ["a"]],
      ["yesterday", ["b"]],
      ["thisWeek", ["c"]],
      ["earlier", ["d"]],
    ]);
  });

  it("hides the summary when it repeats the title and marks archived sessions", () => {
    expect(
      getSessionLastText({
        providerId: "gemini",
        sessionId: "g",
        title: "fix: flaky test",
        summary: "fix: flaky test",
      }),
    ).toBe("");
    expect(
      isArchivedSession({
        providerId: "codex",
        sessionId: "x",
        sourcePath: "/Users/me/.codex/archived_sessions/rollout.jsonl",
      }),
    ).toBe(true);
    expect(
      isArchivedSession({
        providerId: "claude",
        sessionId: "c",
        sourcePath: "/Users/me/archived_sessions/a.jsonl",
      }),
    ).toBe(false);
  });

  it("quotes the project directory in the cd-and-resume command", () => {
    stubUserAgent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");
    expect(buildCdResumeCommand("/tmp/it's", "claude --resume x")).toBe(
      "cd '/tmp/it'\\''s' && claude --resume x",
    );
    vi.unstubAllGlobals();
  });

  it("wraps the resume command with Set-Location for PowerShell on Windows", () => {
    stubUserAgent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)");
    expect(
      buildCdResumeCommand(
        "C:\\work\\it's",
        "$env:OMP_PROFILE='default'; omp --resume 's'",
      ),
    ).toBe(
      "Set-Location 'C:\\work\\it''s'; $env:OMP_PROFILE='default'; omp --resume 's'",
    );
    vi.unstubAllGlobals();
  });

  it("formats message times with the date, adding the year only for past years", () => {
    const thisYear = new Date().getFullYear();
    const recent = new Date(thisYear, 0, 15, 9, 5).getTime();
    const older = new Date(thisYear - 1, 11, 30, 23, 10).getTime();

    expect(formatMessageTime(undefined)).toBe("");
    // 今年：带月日和时分，不带年份
    expect(formatMessageTime(recent)).toMatch(/15/);
    expect(formatMessageTime(recent)).not.toContain(String(thisYear));
    // 往年：带上年份
    expect(formatMessageTime(older)).toContain(String(thisYear - 1));
    expect(formatMessageTime(older)).toMatch(/30/);
  });

  it("groups Cursor sessions directly by metadata cwd without a Project entity", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "cursor",
        sessionId: "11111111-1111-4111-8111-111111111111",
        projectDir: "/workspace/cursor-app",
      },
      {
        providerId: "cursor",
        sessionId: "22222222-2222-4222-8222-222222222222",
        projectDir: "/workspace/cursor-app",
      },
    ];

    const groups = groupSessionsByProviderAndDirectory(sessions, "未知目录");

    expect(groups).toHaveLength(1);
    expect(groups[0].providerId).toBe("cursor");
    expect(groups[0].directories).toHaveLength(1);
    expect(groups[0].directories[0]).toMatchObject({
      projectDir: "/workspace/cursor-app",
      label: "cursor-app",
    });
    expect(
      groups[0].directories[0].sessions.map((session) => session.sessionId),
    ).toEqual([
      "11111111-1111-4111-8111-111111111111",
      "22222222-2222-4222-8222-222222222222",
    ]);
  });

  it("aggregates sessions from different agents under the same project", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "cursor",
        sessionId: "cursor-1",
        projectDir: "/workspace/app/",
      },
      {
        providerId: "codex",
        sessionId: "codex-1",
        projectDir: "/workspace/app",
      },
      {
        providerId: "claude",
        sessionId: "claude-1",
        projectDir: "/workspace/docs",
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录");

    expect(groups).toHaveLength(2);
    expect(groups[0]).toMatchObject({
      projectDir: "/workspace/app",
      label: "app",
      providerIds: ["cursor", "codex"],
    });
    expect(groups[0].sessions.map((session) => session.sessionId)).toEqual([
      "cursor-1",
      "codex-1",
    ]);
    expect(groups[1]).toMatchObject({
      projectDir: "/workspace/docs",
      label: "docs",
      providerIds: ["claude"],
    });
  });

  it("keeps same-named directories on different paths as separate projects", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "codex",
        sessionId: "app-a",
        projectDir: "/work/acme/app",
      },
      {
        providerId: "cursor",
        sessionId: "app-b",
        projectDir: "/tmp/app",
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录");

    expect(groups).toHaveLength(2);
    expect(groups.map((group) => group.projectDir)).toEqual([
      "/work/acme/app",
      "/tmp/app",
    ]);
    expect(groups[0].sessions.map((session) => session.sessionId)).toEqual([
      "app-a",
    ]);
    expect(groups[1].sessions.map((session) => session.sessionId)).toEqual([
      "app-b",
    ]);
  });

  it("uses an unknown project group for sessions without project directories", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "codex",
        sessionId: "codex-1",
        projectDir: null,
      },
      {
        providerId: "claude",
        sessionId: "claude-1",
        projectDir: "   ",
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录");

    expect(groups).toHaveLength(1);
    expect(groups[0]).toMatchObject({
      projectDir: null,
      label: "未知目录",
      providerIds: ["codex", "claude"],
    });
    expect(groups[0].sessions.map((session) => session.sessionId)).toEqual([
      "codex-1",
      "claude-1",
    ]);
  });

  it("maps wts worktrees back to the sibling main checkout", () => {
    expect(
      resolveWtsProjectIdentity(
        "/Users/feng/Codes/cc-switch-wt-cursor-official-sessions",
      ),
    ).toEqual({
      key: "/Users/feng/Codes/cc-switch",
      canonicalDir: "/Users/feng/Codes/cc-switch",
      label: "cc-switch",
      worktreeSlug: "cursor-official-sessions",
    });
    expect(
      resolveWtsProjectIdentity("/Users/feng/Codes/cc-switch-wt-foo-wt-bar"),
    ).toMatchObject({
      key: "/Users/feng/Codes/cc-switch-wt-foo",
      worktreeSlug: "bar",
    });
    expect(
      resolveWtsProjectIdentity("/Users/feng/Codes/sub2api-main-hpchwj"),
    ).toEqual({
      key: "/Users/feng/Codes/sub2api",
      canonicalDir: "/Users/feng/Codes/sub2api",
      label: "sub2api",
      worktreeSlug: "hpchwj",
    });
    expect(
      resolveWtsProjectIdentity("/Users/feng/Codes/sub2api-task-2"),
    ).toEqual({
      key: "/Users/feng/Codes/sub2api",
      canonicalDir: "/Users/feng/Codes/sub2api",
      label: "sub2api",
      worktreeSlug: "2",
    });
    expect(resolveWtsProjectIdentity("/Users/feng/Codes/cc-switch")).toEqual({
      key: "/Users/feng/Codes/cc-switch",
      canonicalDir: "/Users/feng/Codes/cc-switch",
      label: "cc-switch",
      worktreeSlug: null,
    });
  });

  it("aggregates the main checkout and wts worktrees as one project", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "cursor",
        sessionId: "main",
        projectDir: "/Users/feng/Codes/cc-switch",
      },
      {
        providerId: "codex",
        sessionId: "wt-a",
        projectDir: "/Users/feng/Codes/cc-switch-wt-cursor-official-sessions/",
      },
      {
        providerId: "claude",
        sessionId: "wt-b",
        projectDir: "/Users/feng/Codes/cc-switch-wt-session-project-view",
      },
      {
        providerId: "cursor",
        sessionId: "other-repo",
        projectDir: "/tmp/cc-switch-wt-lookalike",
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录");

    expect(groups).toHaveLength(2);
    expect(groups[0]).toMatchObject({
      key: "/Users/feng/Codes/cc-switch",
      projectDir: "/Users/feng/Codes/cc-switch",
      label: "cc-switch",
      providerIds: ["cursor", "codex", "claude"],
      workspaceDirs: [
        "/Users/feng/Codes/cc-switch",
        "/Users/feng/Codes/cc-switch-wt-cursor-official-sessions",
        "/Users/feng/Codes/cc-switch-wt-session-project-view",
      ],
    });
    expect(groups[0].sessions.map((session) => session.sessionId)).toEqual([
      "main",
      "wt-a",
      "wt-b",
    ]);
    expect(groups[1]).toMatchObject({
      key: "/tmp/cc-switch",
      projectDir: "/tmp/cc-switch",
      label: "cc-switch",
      workspaceDirs: ["/tmp/cc-switch-wt-lookalike"],
    });
    expect(groups[1].sessions.map((session) => session.sessionId)).toEqual([
      "other-repo",
    ]);
  });

  it("merges the same macOS path when only letter case differs", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "cursor",
        sessionId: "cursor-1",
        projectDir: "/Users/feng/Codes/content-studio",
      },
      {
        providerId: "codex",
        sessionId: "codex-1",
        projectDir: "/Users/feng/codes/content-studio",
      },
      {
        providerId: "codex",
        sessionId: "codex-wt",
        projectDir: "/Users/feng/Codes/content-studio-wt-review",
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录", {
      caseInsensitive: true,
    });

    expect(groups).toHaveLength(1);
    expect(groups[0]).toMatchObject({
      key: "/users/feng/codes/content-studio",
      projectDir: "/Users/feng/Codes/content-studio",
      label: "content-studio",
      providerIds: ["cursor", "codex"],
      workspaceDirs: [
        "/Users/feng/Codes/content-studio",
        "/Users/feng/Codes/content-studio-wt-review",
      ],
    });
    expect(groups[0].sessions.map((session) => session.sessionId)).toEqual([
      "cursor-1",
      "codex-1",
      "codex-wt",
    ]);
  });

  it("keeps different parent paths separate even when case folding is on", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "cursor",
        sessionId: "main",
        projectDir: "/Users/feng/Codes/cc-switch",
      },
      {
        providerId: "codex",
        sessionId: "old-checkout",
        projectDir: "/Users/feng/Codes/dev/cc-switch",
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录", {
      caseInsensitive: true,
    });

    expect(groups).toHaveLength(2);
    expect(groups.map((group) => group.projectDir)).toEqual([
      "/Users/feng/Codes/cc-switch",
      "/Users/feng/Codes/dev/cc-switch",
    ]);
  });

  it("keeps letter-case variants separate when case folding is off", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "cursor",
        sessionId: "codes",
        projectDir: "/Users/feng/Codes/content-studio",
      },
      {
        providerId: "codex",
        sessionId: "codes-lower",
        projectDir: "/Users/feng/codes/content-studio",
      },
    ];

    const groups = groupSessionsByProject(sessions, "未知目录");

    expect(groups).toHaveLength(2);
    expect(
      resolveWtsProjectIdentity("/Users/feng/Codes/content-studio"),
    ).toEqual({
      key: "/Users/feng/Codes/content-studio",
      canonicalDir: "/Users/feng/Codes/content-studio",
      label: "content-studio",
      worktreeSlug: null,
    });
  });

  it("keeps deletion eligibility in one owner and only deletes Cursor Agent CLI chats", () => {
    expect(
      isSessionDeletable({
        providerId: "codex",
        sessionId: "source-backed",
        sourcePath: "/tmp/session.jsonl",
      }),
    ).toBe(true);
    expect(
      isSessionDeletable({
        providerId: "codex",
        sessionId: "missing-source",
      }),
    ).toBe(false);
    expect(
      isSessionDeletable({
        providerId: "cursor",
        sessionId: "11111111-1111-4111-8111-111111111111",
        sourcePath:
          "/Users/me/.cursor/chats/workspace/11111111-1111-4111-8111-111111111111/store.db",
      }),
    ).toBe(true);
    expect(
      isSessionDeletable({
        providerId: "cursor",
        sessionId: "cursor-with-defensive-source",
        sourcePath: "/tmp/must-not-delete.jsonl",
      }),
    ).toBe(false);
  });

  it("maps resume appearance to the sessionManager i18n keys", () => {
    expect(getSessionResumeI18nKeys("resume")).toEqual({
      labelKey: "sessionManager.resume",
      tooltipKey: "sessionManager.resumeTooltip",
    });
    expect(getSessionResumeI18nKeys("return")).toEqual({
      labelKey: "sessionManager.returnToSession",
      tooltipKey: "sessionManager.returnToSessionTooltip",
    });
    expect(getSessionResumeI18nKeys("returnToCodeG")).toEqual({
      labelKey: "sessionManager.returnToCodeG",
      tooltipKey: "sessionManager.returnToCodeGTooltip",
    });
    expect(getSessionResumeI18nKeys(undefined).labelKey).toBe(
      "sessionManager.resume",
    );
  });

  it("maps centralized Antigravity, WorkBuddy, and global CodeBuddy worktrees back to unambiguous main repos", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "claude",
        sessionId: "main-app",
        projectDir: "/Users/me/Codes/cc-switch",
      },
      {
        providerId: "agy",
        sessionId: "agy-wt",
        projectDir:
          "/Users/me/.gemini/antigravity/worktrees/cc-switch/swarm-ui-ssot",
      },
      {
        providerId: "workbuddy",
        sessionId: "wb-wt",
        projectDir: "/Users/me/WorkBuddy/Worktrees/cc-switch/wb-task",
      },
      {
        providerId: "workbuddy",
        sessionId: "wb-ai-wt",
        projectDir: "/Users/me/WorkBuddy AI/Worktrees/cc-switch/wb-ai-task",
      },
      {
        providerId: "codebuddy",
        sessionId: "cb-global-wt",
        projectDir: "/Users/me/.codebuddy/worktrees/cc-switch/cb-global",
      },
      {
        providerId: "codebuddy",
        sessionId: "cb-local-wt",
        projectDir: "/Users/me/Codes/cc-switch/.codebuddy/worktrees/cb-local",
      },
    ];

    const known = buildKnownRepoDirs(sessions);
    expect(known.get("cc-switch")).toBe("/Users/me/Codes/cc-switch");

    expect(
      resolveWtsProjectIdentity(
        "/Users/me/.gemini/antigravity/worktrees/cc-switch/swarm-ui-ssot",
        { knownRepoDirs: known },
      ),
    ).toEqual({
      key: "/Users/me/Codes/cc-switch",
      canonicalDir: "/Users/me/Codes/cc-switch",
      label: "cc-switch",
      worktreeSlug: "swarm-ui-ssot",
    });

    const groups = groupSessionsByProject(sessions, "未知目录");
    expect(groups).toHaveLength(1);
    expect(groups[0]).toMatchObject({
      key: "/Users/me/Codes/cc-switch",
      projectDir: "/Users/me/Codes/cc-switch",
      label: "cc-switch",
    });
    expect(groups[0].sessions.map((s) => s.sessionId)).toEqual([
      "main-app",
      "agy-wt",
      "wb-wt",
      "wb-ai-wt",
      "cb-global-wt",
      "cb-local-wt",
    ]);
  });

  it("drops ambiguous repo basenames in buildKnownRepoDirs and groups orphan centralized worktrees by root/repo", () => {
    const sessions: SessionMeta[] = [
      {
        providerId: "claude",
        sessionId: "dup-a",
        projectDir: "/Users/me/work/demo",
      },
      {
        providerId: "codex",
        sessionId: "dup-b",
        projectDir: "/tmp/demo",
      },
      {
        providerId: "agy",
        sessionId: "agy-1",
        projectDir: "/Users/me/.gemini/antigravity/worktrees/demo/wt-1",
      },
      {
        providerId: "agy",
        sessionId: "agy-2",
        projectDir: "/Users/me/.gemini/antigravity/worktrees/demo/wt-2",
      },
    ];

    const known = buildKnownRepoDirs(sessions);
    expect(known.has("demo")).toBe(false);

    expect(
      resolveWtsProjectIdentity(
        "/Users/me/.gemini/antigravity/worktrees/demo/wt-1",
        { knownRepoDirs: known },
      ),
    ).toEqual({
      key: "/Users/me/.gemini/antigravity/worktrees/demo",
      canonicalDir: "/Users/me/.gemini/antigravity/worktrees/demo/wt-1",
      label: "demo",
      worktreeSlug: "wt-1",
    });

    const groups = groupSessionsByProject(sessions, "未知目录");
    expect(groups).toHaveLength(3);
    expect(groups[2]).toMatchObject({
      key: "/Users/me/.gemini/antigravity/worktrees/demo",
      projectDir: "/Users/me/.gemini/antigravity/worktrees/demo/wt-1",
      label: "demo",
      workspaceDirs: [
        "/Users/me/.gemini/antigravity/worktrees/demo/wt-1",
        "/Users/me/.gemini/antigravity/worktrees/demo/wt-2",
      ],
    });
    expect(groups[2].sessions.map((s) => s.sessionId)).toEqual([
      "agy-1",
      "agy-2",
    ]);
  });
});
