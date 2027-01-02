import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SessionManagerPruneDialogs } from "@/components/sessions/SessionManagerPruneDialogs";
import { sessionsApi } from "@/lib/api/sessions";

vi.mock("@/lib/api/sessions", () => ({
  sessionsApi: {
    classifyStaleRegisteredWtsWorktrees: vi.fn(),
    classifyLiveStates: vi.fn(),
    scanStaleBuildCaches: vi.fn(),
  },
}));

describe("SessionManagerPruneDialogs build cache option", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(
      sessionsApi.classifyStaleRegisteredWtsWorktrees,
    ).mockResolvedValue({
      removable: [],
      skipped: [],
    });
    vi.mocked(sessionsApi.classifyLiveStates).mockResolvedValue([]);
  });

  it("shows unchecked build cache option, passes buildCacheDays on confirm, and renders summary", async () => {
    const user = userEvent.setup();
    vi.mocked(sessionsApi.scanStaleBuildCaches).mockResolvedValue({
      cacheRoot: "/Volumes/DevCache",
      days: 14,
      staleEntries: 3,
      reclaimableBytes: 5 * 1024 * 1024,
    });

    const execute = vi.fn().mockResolvedValue({
      sessions: 0,
      removed: 0,
      branchesRemoved: 0,
      storage: 0,
      buildCacheReclaimedBytes: 5 * 1024 * 1024,
      errors: [],
    });

    const prune = {
      staleCleanupOpen: true,
      setStaleCleanupOpen: vi.fn(),
      staleCleanupDays: 14,
      setStaleCleanupDays: vi.fn(),
      openStaleCleanup: vi.fn(),
      execute,
    };

    render(
      <SessionManagerPruneDialogs
        sessions={[]}
        currentDir={null}
        prune={prune}
        onDeleted={vi.fn()}
      />,
    );

    const buildCacheCheckbox = await screen.findByRole("checkbox", {
      name: /sessionManager\.cleanup\.buildCaches/,
    });
    expect(buildCacheCheckbox).not.toBeChecked();
    expect(buildCacheCheckbox).not.toBeDisabled();

    // Uncheck default storage cache so confirm is enabled purely by build cache.
    const storageCheckbox = screen.getByRole("checkbox", {
      name: "空目录和失效缓存",
    });
    await user.click(storageCheckbox);

    await user.click(buildCacheCheckbox);
    expect(buildCacheCheckbox).toBeChecked();

    await user.click(screen.getByRole("button", { name: "确认清理" }));

    await waitFor(() => {
      expect(execute).toHaveBeenCalledWith(
        [],
        [],
        false,
        false,
        expect.any(Function),
        expect.any(Function),
        14,
      );
    });
    expect(
      await screen.findByText("sessionManager.cleanup.buildCachesSummary"),
    ).toBeInTheDocument();
  });

  it("disables build cache checkbox when reclaimableBytes is zero", async () => {
    vi.mocked(sessionsApi.scanStaleBuildCaches).mockResolvedValue({
      cacheRoot: "/Volumes/DevCache",
      days: 14,
      staleEntries: 0,
      reclaimableBytes: 0,
    });

    const prune = {
      staleCleanupOpen: true,
      setStaleCleanupOpen: vi.fn(),
      staleCleanupDays: 14,
      setStaleCleanupDays: vi.fn(),
      openStaleCleanup: vi.fn(),
      execute: vi.fn(),
    };

    render(
      <SessionManagerPruneDialogs
        sessions={[]}
        currentDir={null}
        prune={prune}
        onDeleted={vi.fn()}
      />,
    );

    const buildCacheCheckbox = await screen.findByRole("checkbox", {
      name: /sessionManager\.cleanup\.buildCaches/,
    });
    expect(buildCacheCheckbox).not.toBeChecked();
    expect(buildCacheCheckbox).toBeDisabled();
  });

  it("keeps worktree deletion opt-in by default, expands deletion list on check, and handles detached HEAD and recent skipReason", async () => {
    const user = userEvent.setup();
    vi.mocked(sessionsApi.scanStaleBuildCaches).mockResolvedValue({
      cacheRoot: "/Volumes/DevCache",
      days: 14,
      staleEntries: 0,
      reclaimableBytes: 0,
    });
    vi.mocked(
      sessionsApi.classifyStaleRegisteredWtsWorktrees,
    ).mockResolvedValue({
      removable: [
        {
          head: "aaa",
          path: "/Users/me/.gemini/antigravity/worktrees/app/detached-wt",
          repoPath: "/work/app",
          branch: null,
        },
        {
          head: "bbb",
          path: "/Users/me/WorkBuddy/Worktrees/app/feat-wt",
          repoPath: "/work/app",
          branch: "feat/wb",
        },
      ],
      skipped: [
        {
          head: "ccc",
          path: "/Users/me/.gemini/antigravity/worktrees/app/fresh-wt",
          repoPath: "/work/app",
          branch: "feat/fresh",
          skipReason: "recent",
        },
      ],
    });

    const execute = vi.fn().mockResolvedValue({
      sessions: 0,
      removed: 2,
      branchesRemoved: 1,
      storage: 0,
      buildCacheReclaimedBytes: 0,
      errors: [],
    });

    const prune = {
      staleCleanupOpen: true,
      setStaleCleanupOpen: vi.fn(),
      staleCleanupDays: 14,
      setStaleCleanupDays: vi.fn(),
      openStaleCleanup: vi.fn(),
      execute,
    };

    render(
      <SessionManagerPruneDialogs
        sessions={[]}
        currentDir="/work/app"
        prune={prune}
        onDeleted={vi.fn()}
      />,
    );

    const dirCheckbox = await screen.findByRole("checkbox", {
      name: /已合并的工作目录/,
    });
    expect(dirCheckbox).not.toBeChecked();
    expect(
      screen.getByText(/sessionManager\.cleanup\.recent/),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "确认清理" })).toBeDisabled();

    await user.click(dirCheckbox);
    expect(dirCheckbox).toBeChecked();

    // Details list is open immediately and renders detached HEAD cleanly without null/undefined.
    expect(
      screen.getByText(
        "~/.gemini/antigravity/worktrees/app/detached-wt · 游离 HEAD（不删分支）",
      ),
    ).toBeVisible();
    expect(
      screen.getByText("~/WorkBuddy/Worktrees/app/feat-wt · feat/wb"),
    ).toBeVisible();

    const branchCheckbox = screen.getByRole("checkbox", {
      name: /对应的本地分支/,
    });
    expect(branchCheckbox).toBeChecked();
    expect(branchCheckbox).not.toBeDisabled();
    expect(branchCheckbox.parentElement).toHaveTextContent("对应的本地分支 1");

    await user.click(screen.getByRole("button", { name: "确认清理" }));
    await waitFor(() => {
      expect(execute).toHaveBeenCalledWith(
        [],
        expect.arrayContaining([
          expect.objectContaining({ branch: null }),
          expect.objectContaining({ branch: "feat/wb" }),
        ]),
        true,
        false,
        expect.any(Function),
        expect.any(Function),
        null,
      );
    });
  });

  it("disables branch deletion when all removable worktrees are detached HEAD", async () => {
    const user = userEvent.setup();
    vi.mocked(sessionsApi.scanStaleBuildCaches).mockResolvedValue({
      cacheRoot: "/Volumes/DevCache",
      days: 14,
      staleEntries: 0,
      reclaimableBytes: 0,
    });
    vi.mocked(
      sessionsApi.classifyStaleRegisteredWtsWorktrees,
    ).mockResolvedValue({
      removable: [
        {
          head: "aaa",
          path: "/Users/me/.gemini/antigravity/worktrees/app/detached-only",
          repoPath: "/work/app",
          branch: null,
        },
      ],
      skipped: [],
    });

    const execute = vi.fn().mockResolvedValue({
      sessions: 0,
      removed: 1,
      branchesRemoved: 0,
      storage: 0,
      buildCacheReclaimedBytes: 0,
      errors: [],
    });

    const prune = {
      staleCleanupOpen: true,
      setStaleCleanupOpen: vi.fn(),
      staleCleanupDays: 14,
      setStaleCleanupDays: vi.fn(),
      openStaleCleanup: vi.fn(),
      execute,
    };

    render(
      <SessionManagerPruneDialogs
        sessions={[]}
        currentDir="/work/app"
        prune={prune}
        onDeleted={vi.fn()}
      />,
    );

    const dirCheckbox = await screen.findByRole("checkbox", {
      name: /已合并的工作目录/,
    });
    await user.click(dirCheckbox);

    const branchCheckbox = screen.getByRole("checkbox", {
      name: /对应的本地分支/,
    });
    expect(branchCheckbox).toBeDisabled();
    expect(branchCheckbox).not.toBeChecked();
    expect(branchCheckbox.parentElement).toHaveTextContent("对应的本地分支 0");

    await user.click(screen.getByRole("button", { name: "确认清理" }));
    await waitFor(() => {
      expect(execute).toHaveBeenCalledWith(
        [],
        [
          expect.objectContaining({
            path: "/Users/me/.gemini/antigravity/worktrees/app/detached-only",
            branch: null,
          }),
        ],
        false,
        false,
        expect.any(Function),
        expect.any(Function),
        null,
      );
    });
  });

  it("shows filter scope notice, worktree 24h cooldown hint, and default 1h recent-session protection in inactive mode", async () => {
    const user = userEvent.setup();
    const now = 1_700_000_000_000;
    vi.mocked(
      sessionsApi.classifyStaleRegisteredWtsWorktrees,
    ).mockResolvedValue({
      removable: [
        {
          head: "aaa",
          path: "/work/app-wt-old",
          repoPath: "/work/app",
          branch: "feat/old",
        },
      ],
      skipped: [],
    });
    vi.mocked(sessionsApi.classifyLiveStates).mockImplementation(
      async (items) =>
        items.map((item) => ({
          providerId: item.providerId,
          sessionId: item.sessionId,
          isLive: false,
        })),
    );

    const execute = vi.fn().mockResolvedValue({
      sessions: 2,
      removed: 0,
      branchesRemoved: 0,
      storage: 0,
      buildCacheReclaimedBytes: 0,
      errors: [],
    });
    const prune = {
      staleCleanupOpen: true,
      setStaleCleanupOpen: vi.fn(),
      staleCleanupDays: 30,
      setStaleCleanupDays: vi.fn(),
      openStaleCleanup: vi.fn(),
      execute,
    };

    render(
      <SessionManagerPruneDialogs
        sessions={[
          {
            providerId: "codex",
            sessionId: "recent-session",
            title: "Recent Session",
            projectDir: "/work/app",
            sourcePath: "/tmp/recent.jsonl",
            lastActiveAt: now - 10 * 60 * 1000,
          },
          {
            providerId: "codex",
            sessionId: "older-session",
            title: "Older Session",
            projectDir: "/work/app",
            sourcePath: "/tmp/older.jsonl",
            lastActiveAt: now - 3 * 60 * 60 * 1000,
          },
        ]}
        currentDir="/work/app"
        filterSummary="Codex · “demo”"
        prune={prune}
        now={now}
        onDeleted={vi.fn()}
      />,
    );

    expect(
      await screen.findByText(/当前列表筛选（Codex · “demo”）仅作用于闲置会话/),
    ).toBeInTheDocument();
    expect(screen.getByText("（静置超 24 小时）")).toBeInTheDocument();

    // Switch to inactive mode: recent-session is protected by default (1h cooldown).
    await user.click(
      screen.getByRole("tab", { name: "sessionManager.cleanupModeInactive" }),
    );
    const protectRecent = screen.getByRole("checkbox", {
      name: "保留最近 1 小时内活跃的会话",
    });
    expect(protectRecent).toBeChecked();
    expect(
      await screen.findByText("已保留 1 个最近 1 小时内活跃的会话"),
    ).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "闲置会话 1" })).toBeChecked();

    // Uncheck protection: both sessions become eligible.
    await user.click(protectRecent);
    expect(
      await screen.findByRole("checkbox", { name: "闲置会话 2" }),
    ).toBeChecked();
    expect(
      screen.queryByText("已保留 1 个最近 1 小时内活跃的会话"),
    ).not.toBeInTheDocument();
  });
});
