import { createRef } from "react";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi, beforeEach } from "vitest";

import { toast } from "@/lib/toast";
import { settingsApi } from "@/lib/api";
import {
  SkillsPage,
  getSkillsPageHeaderActions,
  type SkillsPageHandle,
} from "@/components/skills/SkillsPage";
import type {
  DiscoverableSkill,
  InstalledSkill,
  SkillRepoFailure,
  SkillRepo,
  SkillsShDiscoverableSkill,
  SkillsShSearchResult,
} from "@/lib/api/skills";

const installMutateAsyncMock = vi.fn();
let discoverableSkillsMock: DiscoverableSkill[] = [];
let skillReposMock: SkillRepo[] = [];
const refetchDiscoverableMock = vi.fn();
const addRepo = vi.fn();
const setToken = vi.fn();
const deleteToken = vi.fn();
let failures: SkillRepoFailure[] = [];
let installed: InstalledSkill[] = [];
let discoveryError: Error | null = null;

// Stable cache so repeated renders see referentially-equal data.
// SkillsPage has `useEffect([skillsShResult, ...])` that calls setState — a
// fresh object every render would loop forever.
const searchCache = new Map<
  string,
  {
    data: SkillsShSearchResult | undefined;
    isLoading: boolean;
    isFetching: boolean;
    isPlaceholderData?: boolean;
    isError?: boolean;
    dataUpdatedAt?: number;
    refetch?: () => void;
  }
>();

const setSearchResult = (
  query: string,
  offset: number,
  result: SkillsShSearchResult | undefined,
  state: Partial<{
    isLoading: boolean;
    isFetching: boolean;
    isPlaceholderData: boolean;
    isError: boolean;
    dataUpdatedAt: number;
    refetch: () => void;
  }> = {},
) => {
  searchCache.set(`${query}:${offset}`, {
    data: result,
    refetch: vi.fn(),
    isLoading: false,
    isFetching: false,
    ...state,
  });
};

vi.mock("@/lib/toast", () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  },
}));

vi.mock("@/hooks/useSkills", () => ({
  useDiscoverableSkills: () => ({
    data: discoverableSkillsMock,
    isLoading: false,
    isFetching: false,
    isError: Boolean(discoveryError),
    error: discoveryError,
  }),
  useRefreshDiscoverableSkills: () => refetchDiscoverableMock,
  useDiscoverableSkillsFailures: () => ({ data: failures }),
  useSkillRepoTokens: () => ({
    data: { hosts: ["forge.example"], secureStorage: true },
  }),
  useSkillRepoTokenActions: () => ({ setToken, deleteToken }),
  useInstalledSkills: () => ({
    data: installed,
    isLoading: false,
  }),
  useInstallSkill: () => ({
    mutateAsync: installMutateAsyncMock,
  }),
  useSkillRepos: () => ({
    data: skillReposMock,
    refetch: vi.fn(),
  }),
  useAddSkillRepo: () => ({
    mutateAsync: addRepo,
  }),
  useRemoveSkillRepo: () => ({
    mutateAsync: vi.fn(),
  }),
  useSearchSkillsSh: (query: string, _limit: number, offset: number) => {
    const cached = searchCache.get(`${query}:${offset}`);
    if (cached) return cached;
    return { data: undefined, isLoading: false, isFetching: false };
  },
}));

const makeSkillsShSkill = (
  overrides: Partial<SkillsShDiscoverableSkill> = {},
): SkillsShDiscoverableSkill => ({
  key: "agent-browser:owner-a:repo-a",
  name: "Agent Browser",
  directory: "agent-browser",
  repoOwner: "owner-a",
  repoName: "repo-a",
  repoBranch: "main",
  installs: 100,
  readmeUrl: "https://example.com/a",
  ...overrides,
});

const makeDiscoverableSkill = (
  overrides: Partial<DiscoverableSkill> = {},
): DiscoverableSkill => ({
  key: "repo-skill:owner-a:repo-a",
  name: "Repo Skill",
  description: "Skill from a configured repository",
  directory: "repo-skill",
  readmeUrl: "https://example.com/repo-skill",
  repoOwner: "owner-a",
  repoName: "repo-a",
  repoBranch: "main",
  ...overrides,
});

const makeSkillRepo = (overrides: Partial<SkillRepo> = {}): SkillRepo => ({
  owner: "owner-a",
  name: "repo-a",
  branch: "main",
  enabled: true,
  ...overrides,
});

describe("SkillsPage - skills.sh install (regression)", () => {
  beforeEach(() => {
    installMutateAsyncMock.mockReset();
    installMutateAsyncMock.mockResolvedValue({});
    discoverableSkillsMock = [];
    skillReposMock = [];
    refetchDiscoverableMock.mockReset();
    installed = [];
    failures = [];
    discoveryError = null;
    addRepo.mockReset().mockResolvedValue({ skills: [], failures: [] });
    vi.clearAllMocks();
    searchCache.clear();
  });

  it("does not treat discovery install as catalog install", async () => {
    const first = makeSkillsShSkill({
      key: "agent-browser:owner-a:repo-a",
      name: "Agent Browser A",
      repoOwner: "owner-a",
      repoName: "repo-a",
    });
    const second = makeSkillsShSkill({
      key: "agent-browser:owner-b:repo-b",
      name: "Agent Browser B",
      repoOwner: "owner-b",
      repoName: "repo-b",
    });

    setSearchResult("agent", 0, {
      skills: [first, second],
      totalCount: 2,
      query: "agent",
    });

    const ref = createRef<SkillsPageHandle>();
    render(<SkillsPage ref={ref} initialApp="claude" />);

    const user = userEvent.setup();

    // Switch to skills.sh source
    await user.click(screen.getByRole("button", { name: /skills\.sh/i }));

    // Type a query and submit
    const input = screen.getByPlaceholderText(
      "skills.skillssh.searchPlaceholder",
    );
    await user.type(input, "agent");
    await user.click(screen.getByRole("button", { name: "skills.search" }));

    // Wait for both cards to render
    await waitFor(() => {
      expect(screen.getByText("Agent Browser A")).toBeInTheDocument();
      expect(screen.getByText("Agent Browser B")).toBeInTheDocument();
    });

    // Click install on the SECOND card (Agent Browser B)
    const secondCard = screen
      .getByText("Agent Browser B")
      .closest("div.glass-card");
    expect(secondCard).not.toBeNull();
    const installButton = secondCard!.querySelector(
      "button:last-of-type",
    ) as HTMLButtonElement;
    expect(installButton).not.toBeNull();
    await user.click(installButton);

    await waitFor(() => {
      expect(toast.info).toHaveBeenCalledWith(
        "skills.core.installFromCatalogOnly",
      );
    });
    expect(installMutateAsyncMock).not.toHaveBeenCalled();
  });

  it("keeps skills.sh results when submitting the same query again", async () => {
    const figmaSkill = makeSkillsShSkill({
      key: "figma-use:figma:mcp-server-guide",
      name: "figma-use",
      directory: "figma-use",
      repoOwner: "figma",
      repoName: "mcp-server-guide",
    });

    setSearchResult("figma", 0, {
      skills: [figmaSkill],
      totalCount: 1,
      query: "figma",
    });

    render(<SkillsPage initialApp="claude" />);
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: /skills\.sh/i }));
    const input = screen.getByPlaceholderText(
      "skills.skillssh.searchPlaceholder",
    );
    await user.type(input, "figma");

    const searchButton = screen.getByRole("button", {
      name: "skills.search",
    });
    await user.click(searchButton);

    await waitFor(() => {
      expect(screen.getByText("figma-use")).toBeInTheDocument();
    });

    await user.click(searchButton);

    expect(screen.getByText("figma-use")).toBeInTheDocument();
  });

  it("shows the skills.sh loading state while a new query is fetching", async () => {
    const figmaSkill = makeSkillsShSkill({
      key: "figma-use:figma:mcp-server-guide",
      name: "figma-use",
      directory: "figma-use",
      repoOwner: "figma",
      repoName: "mcp-server-guide",
    });

    setSearchResult("figma", 0, {
      skills: [figmaSkill],
      totalCount: 1,
      query: "figma",
    });
    setSearchResult("react", 0, undefined, { isFetching: true });

    render(<SkillsPage initialApp="claude" />);
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: /skills\.sh/i }));
    const input = screen.getByPlaceholderText(
      "skills.skillssh.searchPlaceholder",
    );
    await user.type(input, "figma");

    const searchButton = screen.getByRole("button", {
      name: "skills.search",
    });
    await user.click(searchButton);

    await waitFor(() => {
      expect(screen.getByText("figma-use")).toBeInTheDocument();
    });

    await user.clear(input);
    await user.type(input, "react");
    await user.click(searchButton);

    expect(screen.getByText("skills.skillssh.loading")).toBeInTheDocument();
  });

  it("reports the effective skills.sh source to parent chrome", async () => {
    const onSourceChange = vi.fn();

    render(<SkillsPage initialApp="claude" onSourceChange={onSourceChange} />);

    await waitFor(() => {
      expect(onSourceChange).toHaveBeenCalledWith("skillssh");
    });
  });

  it("keeps the repository source when configured repositories return no discoverable skills", async () => {
    skillReposMock = [makeSkillRepo()];
    const onSourceChange = vi.fn();

    render(<SkillsPage initialApp="claude" onSourceChange={onSourceChange} />);

    await waitFor(() => {
      expect(onSourceChange).toHaveBeenCalledWith("repos");
    });
    expect(
      screen.getByPlaceholderText("skills.searchPlaceholder"),
    ).toBeVisible();
  });

  it("can switch back to repository results after discoverable skills refresh", async () => {
    const onSourceChange = vi.fn();
    const user = userEvent.setup();
    const { rerender } = render(
      <SkillsPage initialApp="claude" onSourceChange={onSourceChange} />,
    );

    await waitFor(() => {
      expect(onSourceChange).toHaveBeenCalledWith("skillssh");
    });

    await user.click(screen.getByRole("button", { name: /skills\.sh/i }));

    discoverableSkillsMock = [makeDiscoverableSkill()];
    skillReposMock = [makeSkillRepo()];
    rerender(
      <SkillsPage initialApp="claude" onSourceChange={onSourceChange} />,
    );

    await user.click(
      screen.getByRole("button", { name: "skills.searchSource.repos" }),
    );

    expect(screen.getByText("Repo Skill")).toBeInTheDocument();
    expect(onSourceChange).toHaveBeenCalledWith("repos");
  });

  it("exposes repository-only header actions for the parent chrome", () => {
    expect(
      getSkillsPageHeaderActions("repos").map((action) => action.key),
    ).toEqual(["refresh-repos", "manage-repos"]);
    expect(
      getSkillsPageHeaderActions("skillssh").map((action) => action.key),
    ).toEqual(["manage-repos"]);
  });

  it("retries a failed skills.sh first page without changing the query", async () => {
    const refetch = vi.fn();
    setSearchResult("react", 0, undefined, { isError: true, refetch });
    render(<SkillsPage />);
    await userEvent.type(
      screen.getByRole("textbox", { name: "skillsPage.discover.skillsShAria" }),
      "react{Enter}",
    );
    expect(screen.getByText("skills.skillssh.error")).toBeVisible();
    expect(
      screen.queryByText("skills.skillssh.noResults"),
    ).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "common.retry" }));
    expect(refetch).toHaveBeenCalledTimes(1);
  });

  it("refreshes from page zero and replaces background-refetched pages without duplicating skills", async () => {
    const refetch = vi.fn();
    const first = makeSkillsShSkill();
    const second = makeSkillsShSkill({ key: "next", name: "Page 2" });
    const page2 = { skills: [first, second], totalCount: 25, query: "react" };
    setSearchResult(
      "react",
      0,
      { skills: [first], totalCount: 25, query: "react" },
      { refetch },
    );
    setSearchResult("react", 20, page2, { dataUpdatedAt: 1 });
    const ref = createRef<SkillsPageHandle>();
    const { rerender } = render(<SkillsPage ref={ref} />);
    const input = screen.getByRole("textbox", {
      name: "skillsPage.discover.skillsShAria",
    });
    await userEvent.type(input, "react{Enter}");
    await screen.findByText("Agent Browser");
    act(() => ref.current!.refresh());
    expect(refetch).toHaveBeenCalledTimes(1);
    expect(screen.getByText("Agent Browser")).toBeVisible();
    await userEvent.click(
      screen.getByRole("button", { name: "skills.skillssh.loadMore" }),
    );
    await screen.findByText("Page 2");
    setSearchResult("react", 20, { ...page2 }, { dataUpdatedAt: 2 });
    rerender(<SkillsPage ref={ref} />);
    expect(screen.getAllByText("Agent Browser")).toHaveLength(1);
    expect(screen.getAllByText("Page 2")).toHaveLength(1);
    await userEvent.type(input, "{Enter}");
    await waitFor(() => expect(refetch).toHaveBeenCalledTimes(2));
    expect(screen.queryByText("Page 2")).not.toBeInTheDocument();
    expect(screen.getByText("Agent Browser")).toBeVisible();
  });

  it("allows an explicit empty repository view and a shortcut back to skills.sh", async () => {
    render(<SkillsPage />);
    await userEvent.click(
      screen.getByRole("button", { name: "skills.searchSource.repos" }),
    );
    expect(screen.getByText("skills.repo.empty")).toBeVisible();
    expect(
      screen.queryByText("skillsPage.discover.noneRead"),
    ).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "skills.sh" }));
    expect(
      screen.getByRole("textbox", { name: "skillsPage.discover.skillsShAria" }),
    ).toBeVisible();
  });

  it("shows paths for ambiguous names within one host and opens docs on that host", async () => {
    const openExternal = vi
      .spyOn(settingsApi, "openExternal")
      .mockResolvedValue(undefined);
    skillReposMock = [makeSkillRepo({ host: "forge.example" })];
    discoverableSkillsMock = [
      makeDiscoverableSkill({
        repoHost: "forge.example",
        directory: "skills/a",
        readmeUrl: undefined,
      }),
      makeDiscoverableSkill({
        repoHost: "forge.example",
        directory: "skills/b",
        key: "b",
      }),
      makeDiscoverableSkill({ directory: "skills/c", key: "c" }),
    ];
    render(<SkillsPage />);
    expect(screen.getByText("skills/a")).toBeVisible();
    expect(screen.getByText("skills/b")).toBeVisible();
    expect(screen.queryByText("skills/c")).not.toBeInTheDocument();
    await userEvent.click(
      screen.getAllByRole("button", { name: "skills.view" })[0],
    );
    expect(openExternal).toHaveBeenCalledWith(
      "https://forge.example/owner-a/repo-a",
    );
    await userEvent.click(
      screen.getAllByRole("button", { name: "skills.view" })[1],
    );
    expect(openExternal).toHaveBeenCalledWith("https://example.com/repo-skill");
    openExternal.mockRestore();
  });

  it("does not mistake another host for an installation or offer an uninstall from discovery", () => {
    skillReposMock = [makeSkillRepo()];
    installed = [
      {
        id: "local:demo",
        name: "Demo",
        directory: "repo-skill",
        repoOwner: "owner-a",
        repoName: "repo-a",
        installedAt: 1,
        updatedAt: 1,
        apps: {
          claude: true,
          codex: false,
          gemini: false,
          opencode: false,
          openclaw: false,
          hermes: false,
          pi: false,
        },
      },
    ];
    discoverableSkillsMock = [
      makeDiscoverableSkill({
        repoHost: "gitlab.example.com",
        directory: "skills/repo-skill",
      }),
    ];
    const { rerender } = render(<SkillsPage />);
    expect(screen.queryByText("skills.installed")).not.toBeInTheDocument();
    expect(screen.getByText("skillsPage.discover.dirTaken")).toBeVisible();
    discoverableSkillsMock = [
      makeDiscoverableSkill({ repoHost: "github.com" }),
    ];
    rerender(<SkillsPage />);
    expect(screen.getByText("skills.installed")).toBeVisible();
    expect(screen.queryByText("skills.uninstall")).not.toBeInTheDocument();
    expect(screen.queryByText("skills.install")).not.toBeInTheDocument();
  });

  it("distinguishes empty results, per-repo failures and query errors, with a forced retry", async () => {
    skillReposMock = [makeSkillRepo()];
    const { rerender } = render(<SkillsPage />);
    expect(screen.getByText("skillsPage.discover.noneRead")).toBeVisible();
    failures = [
      {
        owner: "owner-a",
        name: "repo-a",
        branch: "main",
        error: "unavailable",
      },
    ];
    rerender(<SkillsPage />);
    expect(screen.getByText("skillsPage.discover.loadFailed")).toBeVisible();
    expect(screen.getByText("skillsPage.repoFail.title")).toBeVisible();
    expect(
      screen.queryByText("skillsPage.discover.noneRead"),
    ).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "common.retry" }));
    expect(refetchDiscoverableMock).toHaveBeenCalledTimes(1);
    failures = [];
    discoveryError = new Error("offline");
    skillReposMock = [];
    rerender(<SkillsPage />);
    expect(screen.getByText("offline")).toBeVisible();
    expect(screen.queryByText("skills.repo.empty")).not.toBeInTheDocument();
  });

  it("keeps successes on partial failure and wires repository toggle, credentials and single-repository errors", async () => {
    const bad = makeSkillRepo({ owner: "other", host: "forge.example" });
    skillReposMock = [makeSkillRepo(), bad];
    failures = [
      {
        owner: bad.owner,
        name: bad.name,
        branch: bad.branch,
        error: "unavailable",
      },
    ];
    discoverableSkillsMock = [makeDiscoverableSkill()];
    const ref = createRef<SkillsPageHandle>();
    render(<SkillsPage ref={ref} />);
    expect(screen.getByText("Repo Skill")).toBeVisible();
    expect(screen.getByText("skillsPage.repoFail.title")).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "common.retry" }));
    expect(refetchDiscoverableMock).toHaveBeenCalledTimes(1);
    act(() => ref.current!.openRepoManager());
    expect(
      await screen.findByText("skillsPage.repos.readFailed"),
    ).toBeVisible();
    await userEvent.click(
      screen.getAllByRole("checkbox", {
        name: "skillsPage.repos.enableAria",
      })[1],
    );
    expect(addRepo).toHaveBeenCalledWith({ ...bad, enabled: false });
    await userEvent.click(
      screen.getByRole("button", { name: "skills.repo.token.removeAria" }),
    );
    expect(deleteToken).toHaveBeenCalledWith("forge.example");
    const host = screen.getByLabelText("skills.repo.token.host");
    await userEvent.clear(host);
    await userEvent.type(host, "forge.example");
    await userEvent.type(
      screen.getByLabelText("skills.repo.token.value"),
      "example-token",
    );
    await userEvent.click(
      screen.getByRole("button", { name: "skills.repo.token.save" }),
    );
    expect(setToken).toHaveBeenCalledWith("forge.example", "example-token");
    addRepo.mockResolvedValueOnce({ skills: [], failures });
    await userEvent.type(
      screen.getByLabelText("skills.repo.url"),
      "https://forge.example/other/repo-a",
    );
    await userEvent.click(
      screen.getByRole("button", { name: "skills.repo.add" }),
    );
    expect(addRepo).toHaveBeenCalledWith(bad);
    expect(toast.warning).toHaveBeenCalledWith("skillsPage.repoFail.title", {
      closeButton: true,
    });
    expect(toast.success).not.toHaveBeenCalled();
    expect(refetchDiscoverableMock).toHaveBeenCalledTimes(1);
  });
});
