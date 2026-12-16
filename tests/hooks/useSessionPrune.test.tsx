import type { ReactNode } from "react";
import { renderHook } from "@testing-library/react";
import { QueryClientProvider } from "@tanstack/react-query";
import { it, expect, vi } from "vitest";
import { createTestQueryClient } from "../utils/testQueryClient";
import { useSessionPrune } from "@/components/sessions/useSessionPrune";
import type { WtsRegisteredWorktreeAssessment } from "@/lib/api/sessions";

const api = vi.hoisted(() => ({
  pruneSessionStorage: vi.fn(),
  removeStaleRegisteredWtsWorktrees: vi.fn(),
}));
vi.mock("@/lib/api", () => ({ sessionsApi: api }));

function setup() {
  const client = createTestQueryClient();
  return renderHook(useSessionPrune, {
    wrapper: ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  }).result.current;
}
it("reports partial batch results without global cleanup in project scope", async () => {
  const items = ["a", "b"].map(
    (path) => ({ path }) as WtsRegisteredWorktreeAssessment,
  );
  api.removeStaleRegisteredWtsWorktrees.mockResolvedValue({
    removed: 1,
    branchesRemoved: 1,
    failed: [{ path: "b", error: "dirty" }],
  });
  const result = await setup().execute(
    [],
    items,
    true,
    false,
    vi.fn(),
    vi.fn(),
  );
  expect(result).toMatchObject({
    removed: 1,
    branchesRemoved: 1,
    errors: ["b · dirty"],
  });
  expect(api.removeStaleRegisteredWtsWorktrees).toHaveBeenCalledTimes(1);
  expect(api.pruneSessionStorage).not.toHaveBeenCalled();
});
it("includes empty storage results and reports errors", async () => {
  api.pruneSessionStorage
    .mockResolvedValueOnce({
      cursor: { bucketsRemoved: 2, staleChatsRemoved: 0, orphanDirsRemoved: 0 },
      claudePartitionsRemoved: 0,
      codexEmptyDirsRemoved: 1,
      geminiPartitionsRemoved: 0,
      grokPartitionsRemoved: 0,
      cursorDesktopWorkspacesRemoved: 0,
    })
    .mockRejectedValueOnce(new Error("disk busy"));
  const run = () => setup().execute([], [], false, true, vi.fn(), vi.fn());
  expect((await run()).storage).toBe(3);
  expect((await run()).errors).toEqual(["disk busy"]);
});
