import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { NewSessionDialog } from "@/components/sessions/NewSessionDialog";
import { sessionsApi } from "@/lib/api";
import type { SessionMeta } from "@/types";

vi.mock("@/lib/api", () => ({
  sessionsApi: {
    listWtsWorkspaces: vi.fn(),
  },
  settingsApi: {
    pickDirectory: vi.fn(),
  },
}));

function makeSession(
  id: string,
  projectDir: string,
  lastActiveAt: number,
): SessionMeta {
  return {
    providerId: "claude",
    sessionId: id,
    title: id,
    projectDir,
    lastActiveAt,
  };
}

describe("NewSessionDialog", () => {
  beforeEach(() => {
    vi.mocked(sessionsApi.listWtsWorkspaces).mockResolvedValue({
      isGitRepo: false,
      workspaces: [],
    });
  });

  it("does not overwrite a user-cleared project path when sessions refresh", async () => {
    const initialSessions = [makeSession("s1", "/work/repo-a", 100)];
    const refreshedSessions = [
      makeSession("s1", "/work/repo-a", 100),
      makeSession("s2", "/work/repo-b", 200),
    ];

    const { rerender } = render(
      <NewSessionDialog
        open={true}
        onOpenChange={() => undefined}
        sessions={initialSessions}
        selectedSession={null}
        providerFilter="all"
        onLaunch={() => undefined}
      />,
    );

    const input = screen.getByLabelText("项目目录") as HTMLInputElement;
    await waitFor(() => expect(input.value).toBe("/work/repo-a"));

    fireEvent.change(input, { target: { value: "" } });
    expect(input.value).toBe("");

    rerender(
      <NewSessionDialog
        open={true}
        onOpenChange={() => undefined}
        sessions={refreshedSessions}
        selectedSession={null}
        providerFilter="all"
        onLaunch={() => undefined}
      />,
    );

    expect(input.value).toBe("");
  });

  it("populates the default project path when sessions arrive after opening", async () => {
    const arrivedSessions = [makeSession("s1", "/work/repo-arrived", 300)];

    const { rerender } = render(
      <NewSessionDialog
        open={true}
        onOpenChange={() => undefined}
        sessions={[]}
        selectedSession={null}
        providerFilter="all"
        onLaunch={() => undefined}
      />,
    );

    const input = screen.getByLabelText("项目目录") as HTMLInputElement;
    expect(input.value).toBe("");

    rerender(
      <NewSessionDialog
        open={true}
        onOpenChange={() => undefined}
        sessions={arrivedSessions}
        selectedSession={null}
        providerFilter="all"
        onLaunch={() => undefined}
      />,
    );

    await waitFor(() => expect(input.value).toBe("/work/repo-arrived"));
  });

  it("preserves a custom path typed before sessions arrive", async () => {
    const arrivedSessions = [makeSession("s1", "/work/repo-arrived", 300)];

    const { rerender } = render(
      <NewSessionDialog
        open={true}
        onOpenChange={() => undefined}
        sessions={[]}
        selectedSession={null}
        providerFilter="all"
        onLaunch={() => undefined}
      />,
    );

    const input = screen.getByLabelText("项目目录") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "/work/custom" } });
    expect(input.value).toBe("/work/custom");

    rerender(
      <NewSessionDialog
        open={true}
        onOpenChange={() => undefined}
        sessions={arrivedSessions}
        selectedSession={null}
        providerFilter="all"
        onLaunch={() => undefined}
      />,
    );

    expect(input.value).toBe("/work/custom");
  });
});
