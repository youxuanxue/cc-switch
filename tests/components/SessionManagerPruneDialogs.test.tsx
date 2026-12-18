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
        true,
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
});
