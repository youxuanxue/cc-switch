import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import ProjectsGovernancePage from "@/components/projects/ProjectsGovernancePage";
import { settingsApi } from "@/lib/api";
import { platformApi } from "@/lib/api/platform";
import { toast } from "@/lib/toast";

vi.mock("@/lib/api", () => ({
  settingsApi: {
    selectConfigDirectory: vi.fn(),
  },
}));

vi.mock("@/lib/api/platform", () => ({
  platformApi: {
    inspectProject: vi.fn(),
    applyProject: vi.fn(),
    listManagedProjects: vi.fn(),
    registerManagedProjects: vi.fn(),
    unregisterManagedProject: vi.fn(),
  },
}));

vi.mock("@/lib/toast", () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
    warning: vi.fn(),
  },
}));

const STORAGE_KEY = "cc-switch:managed-projects:v1";
const MIGRATED_KEY = "cc-switch:managed-projects:migrated:v1";

describe("ProjectsGovernancePage", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    vi.mocked(platformApi.listManagedProjects).mockResolvedValue([]);
    vi.mocked(platformApi.registerManagedProjects).mockImplementation(
      async (paths) => paths,
    );
    vi.mocked(platformApi.unregisterManagedProject).mockResolvedValue([]);
  });

  it("adds a Git project, applies governance rules, and removes it", async () => {
    const user = userEvent.setup();
    vi.mocked(settingsApi.selectConfigDirectory).mockResolvedValue(
      "/work/alpha",
    );
    vi.mocked(platformApi.inspectProject).mockResolvedValue({
      path: "/work/alpha",
      name: "alpha",
      is_git: true,
      branch: "main",
      status: "not_applied",
      installed_version: null,
      bundled_version: "2026-12-17-production.2",
    });
    vi.mocked(platformApi.applyProject).mockResolvedValue({
      path: "/work/alpha",
      name: "alpha",
      is_git: true,
      branch: "main",
      status: "up_to_date",
      installed_version: "2026-12-17-production.2",
      bundled_version: "2026-12-17-production.2",
    });

    render(<ProjectsGovernancePage />);

    expect(screen.getByText("projects.emptyTitle")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "projects.add" }));

    expect(await screen.findByText("/work/alpha")).toBeInTheDocument();
    expect(screen.getByText("projects.status.notApplied")).toBeInTheDocument();
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([
      "/work/alpha",
    ]);

    await user.click(
      screen.getByRole("button", { name: "projects.actions.apply" }),
    );

    expect(platformApi.applyProject).toHaveBeenCalledWith("/work/alpha");
    expect(
      await screen.findByText("projects.status.upToDate"),
    ).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: "projects.actions.remove" }),
    );

    await waitFor(() => {
      expect(screen.queryByText("/work/alpha")).not.toBeInTheDocument();
    });
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([]);
  });

  it("rejects non-Git directories when adding", async () => {
    const user = userEvent.setup();
    vi.mocked(settingsApi.selectConfigDirectory).mockResolvedValue(
      "/tmp/not-a-repo",
    );
    vi.mocked(platformApi.inspectProject).mockResolvedValue({
      path: "/tmp/not-a-repo",
      name: "not-a-repo",
      is_git: false,
      branch: null,
      status: "not_git",
      installed_version: null,
      bundled_version: "2026-12-17-production.2",
    });

    render(<ProjectsGovernancePage />);
    await user.click(screen.getByRole("button", { name: "projects.add" }));

    await waitFor(() => {
      expect(platformApi.inspectProject).toHaveBeenCalledWith(
        "/tmp/not-a-repo",
      );
    });
    expect(screen.queryByText("/tmp/not-a-repo")).not.toBeInTheDocument();
  });

  it("applies all pending projects in one click", async () => {
    const user = userEvent.setup();
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify(["/work/repo-a", "/work/repo-b"]),
    );
    vi.mocked(platformApi.inspectProject).mockImplementation(async (p) => ({
      path: p,
      name: p.split("/").pop() ?? p,
      is_git: true,
      branch: "main",
      status: p.endsWith("repo-a") ? "not_applied" : "outdated",
      installed_version: p.endsWith("repo-a") ? null : "old",
      bundled_version: "2026-12-17-production.2",
    }));
    vi.mocked(platformApi.applyProject).mockImplementation(async (p) => ({
      path: p,
      name: p.split("/").pop() ?? p,
      is_git: true,
      branch: "main",
      status: "up_to_date",
      installed_version: "2026-12-17-production.2",
      bundled_version: "2026-12-17-production.2",
    }));

    render(<ProjectsGovernancePage />);

    const applyAllBtn = await screen.findByRole("button", {
      name: "projects.applyAll",
    });
    await user.click(applyAllBtn);

    await waitFor(() => {
      expect(platformApi.applyProject).toHaveBeenCalledTimes(2);
    });
    expect(await screen.findAllByText("projects.status.upToDate")).toHaveLength(
      2,
    );
  });

  it("shows readable drift error and allows confirmed force overwrite", async () => {
    const user = userEvent.setup();
    localStorage.setItem(STORAGE_KEY, JSON.stringify(["/work/alpha"]));
    vi.mocked(platformApi.inspectProject).mockResolvedValue({
      path: "/work/alpha",
      name: "alpha",
      is_git: true,
      branch: "main",
      status: "outdated",
      installed_version: "2026-12-25-production.7",
      bundled_version: "2026-12-30.1",
    });
    vi.mocked(platformApi.applyProject)
      .mockRejectedValueOnce(
        "managed_rule_modified:.cursor/rules/product-dev.mdc",
      )
      .mockResolvedValueOnce({
        path: "/work/alpha",
        name: "alpha",
        is_git: true,
        branch: "main",
        status: "up_to_date",
        installed_version: "2026-12-30.1",
        bundled_version: "2026-12-30.1",
      });

    render(<ProjectsGovernancePage />);

    const updateBtn = await screen.findByRole("button", {
      name: "projects.actions.update",
    });
    await user.click(updateBtn);

    expect(
      await screen.findByText("projects.errors.managed_rule_modified"),
    ).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: "projects.actions.forceApply" }),
    );
    expect(
      await screen.findByText("projects.drift.confirmTitle"),
    ).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: "projects.drift.confirmAction" }),
    );

    await waitFor(() => {
      expect(platformApi.applyProject).toHaveBeenNthCalledWith(
        2,
        "/work/alpha",
        { force: true },
      );
    });
    expect(
      await screen.findByText("projects.status.upToDate"),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("projects.errors.managed_rule_modified"),
    ).not.toBeInTheDocument();
  });

  it("merges backend registry with legacy localStorage paths and mirrors add/remove", async () => {
    const user = userEvent.setup();
    localStorage.setItem(STORAGE_KEY, JSON.stringify(["/work/legacy"]));
    vi.mocked(platformApi.listManagedProjects).mockResolvedValue([
      "/work/from-cli",
    ]);
    vi.mocked(platformApi.registerManagedProjects).mockResolvedValue([
      "/work/from-cli",
      "/work/legacy",
    ]);
    vi.mocked(platformApi.unregisterManagedProject).mockResolvedValue([
      "/work/legacy",
    ]);
    vi.mocked(platformApi.inspectProject).mockImplementation(async (path) => ({
      path,
      name: path.split("/").pop() ?? "project",
      is_git: true,
      branch: "main",
      status: "up_to_date",
      installed_version: "2027-01-02.1",
      bundled_version: "2027-01-02.1",
    }));

    render(<ProjectsGovernancePage />);

    expect(await screen.findByText("/work/from-cli")).toBeInTheDocument();
    expect(await screen.findByText("/work/legacy")).toBeInTheDocument();
    expect(platformApi.registerManagedProjects).toHaveBeenCalledWith([
      "/work/legacy",
    ]);

    const removeButtons = screen.getAllByRole("button", {
      name: "projects.actions.remove",
    });
    await user.click(removeButtons[0]);

    expect(platformApi.unregisterManagedProject).toHaveBeenCalledWith(
      "/work/from-cli",
    );
  });

  it("drops CLI-removed projects after initial migration instead of resurrecting them from localStorage", async () => {
    localStorage.setItem(MIGRATED_KEY, "1");
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify(["/work/kept", "/work/removed-by-cli"]),
    );
    vi.mocked(platformApi.listManagedProjects).mockResolvedValue([
      "/work/kept",
    ]);
    vi.mocked(platformApi.inspectProject).mockResolvedValue({
      path: "/work/kept",
      name: "kept",
      is_git: true,
      branch: "main",
      status: "up_to_date",
      installed_version: "2027-01-02.1",
      bundled_version: "2027-01-02.1",
    });

    render(<ProjectsGovernancePage />);

    expect(await screen.findByText("/work/kept")).toBeInTheDocument();
    await waitFor(() => {
      expect(
        screen.queryByText("/work/removed-by-cli"),
      ).not.toBeInTheDocument();
    });
    expect(platformApi.registerManagedProjects).not.toHaveBeenCalled();
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([
      "/work/kept",
    ]);
  });

  it("does not clobber concurrent user add when mount syncRegistry resolves later", async () => {
    const user = userEvent.setup();
    let resolveList!: (value: string[]) => void;
    vi.mocked(platformApi.listManagedProjects).mockReturnValue(
      new Promise<string[]>((resolve) => {
        resolveList = resolve;
      }),
    );
    vi.mocked(settingsApi.selectConfigDirectory).mockResolvedValue(
      "/work/added-during-mount",
    );
    vi.mocked(platformApi.inspectProject).mockResolvedValue({
      path: "/work/added-during-mount",
      name: "added-during-mount",
      is_git: true,
      branch: "main",
      status: "not_applied",
      installed_version: null,
      bundled_version: "2027-01-02.1",
    });

    render(<ProjectsGovernancePage />);

    await user.click(screen.getByRole("button", { name: "projects.add" }));
    expect(
      await screen.findByText("/work/added-during-mount"),
    ).toBeInTheDocument();

    resolveList([]);
    await waitFor(() => {
      expect(screen.getByText("/work/added-during-mount")).toBeInTheDocument();
    });
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([
      "/work/added-during-mount",
    ]);
  });

  it("shows error toast and does not mutate state when registerManagedProjects fails", async () => {
    const user = userEvent.setup();
    vi.mocked(settingsApi.selectConfigDirectory).mockResolvedValue(
      "/work/fail-add",
    );
    vi.mocked(platformApi.inspectProject).mockResolvedValue({
      path: "/work/fail-add",
      name: "fail-add",
      is_git: true,
      branch: "main",
      status: "not_applied",
      installed_version: null,
      bundled_version: "2027-01-02.1",
    });
    vi.mocked(platformApi.registerManagedProjects).mockRejectedValue(
      new Error("operation_lock_busy"),
    );

    render(<ProjectsGovernancePage />);
    await user.click(screen.getByRole("button", { name: "projects.add" }));

    await waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith(
        expect.stringContaining("operation_lock_busy"),
      );
    });
    expect(screen.queryByText("/work/fail-add")).not.toBeInTheDocument();
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([]);
  });

  it("shows error toast and keeps project when unregisterManagedProject fails", async () => {
    const user = userEvent.setup();
    localStorage.setItem(MIGRATED_KEY, "1");
    vi.mocked(platformApi.listManagedProjects).mockResolvedValue([
      "/work/keep-me",
    ]);
    vi.mocked(platformApi.inspectProject).mockResolvedValue({
      path: "/work/keep-me",
      name: "keep-me",
      is_git: true,
      branch: "main",
      status: "up_to_date",
      installed_version: "2027-01-02.1",
      bundled_version: "2027-01-02.1",
    });
    vi.mocked(platformApi.unregisterManagedProject).mockRejectedValue(
      new Error("disk full"),
    );

    render(<ProjectsGovernancePage />);
    expect(await screen.findByText("/work/keep-me")).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: "projects.actions.remove" }),
    );

    await waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith(
        expect.stringContaining("disk full"),
      );
    });
    expect(screen.getByText("/work/keep-me")).toBeInTheDocument();
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([
      "/work/keep-me",
    ]);
  });

  it("adopts canonical path returned by registerManagedProjects and warns on symlink duplicate", async () => {
    const user = userEvent.setup();
    vi.mocked(settingsApi.selectConfigDirectory).mockResolvedValue(
      "/tmp/alpha",
    );
    vi.mocked(platformApi.inspectProject).mockImplementation(async (p) => ({
      path: p,
      name: "alpha",
      is_git: true,
      branch: "main",
      status: "not_applied",
      installed_version: null,
      bundled_version: "2027-01-02.1",
    }));
    vi.mocked(platformApi.registerManagedProjects).mockResolvedValue([
      "/private/tmp/alpha",
    ]);

    render(<ProjectsGovernancePage />);
    await user.click(screen.getByRole("button", { name: "projects.add" }));

    expect(await screen.findByText("/private/tmp/alpha")).toBeInTheDocument();
    expect(screen.queryByText("/tmp/alpha")).not.toBeInTheDocument();
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([
      "/private/tmp/alpha",
    ]);

    // Selecting the symlink path again resolves to the same canonical entry
    await user.click(screen.getByRole("button", { name: "projects.add" }));
    await waitFor(() => {
      expect(toast.warning).toHaveBeenCalledWith("projects.toast.alreadyAdded");
    });
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([
      "/private/tmp/alpha",
    ]);
  });

  it("serializes remove after in-flight mount migration registerManagedProjects", async () => {
    const user = userEvent.setup();
    localStorage.setItem(STORAGE_KEY, JSON.stringify(["/work/legacy"]));
    vi.mocked(platformApi.listManagedProjects).mockResolvedValue([]);
    let resolveMigration!: (value: string[]) => void;
    vi.mocked(platformApi.registerManagedProjects).mockReturnValue(
      new Promise<string[]>((resolve) => {
        resolveMigration = resolve;
      }),
    );
    vi.mocked(platformApi.unregisterManagedProject).mockResolvedValue([]);
    vi.mocked(platformApi.inspectProject).mockResolvedValue({
      path: "/work/legacy",
      name: "legacy",
      is_git: true,
      branch: "main",
      status: "up_to_date",
      installed_version: "2027-01-02.1",
      bundled_version: "2027-01-02.1",
    });

    render(<ProjectsGovernancePage />);
    expect(await screen.findByText("/work/legacy")).toBeInTheDocument();
    await waitFor(() => {
      expect(platformApi.registerManagedProjects).toHaveBeenCalledWith([
        "/work/legacy",
      ]);
    });

    await user.click(
      screen.getByRole("button", { name: "projects.actions.remove" }),
    );
    // Must not call unregister while migration register is still in flight
    expect(platformApi.unregisterManagedProject).not.toHaveBeenCalled();

    resolveMigration(["/work/legacy"]);
    await waitFor(() => {
      expect(platformApi.unregisterManagedProject).toHaveBeenCalledWith(
        "/work/legacy",
      );
    });
    await waitFor(() => {
      expect(screen.queryByText("/work/legacy")).not.toBeInTheDocument();
    });
  });

  it("refreshes project list from backend registry when clicking Refresh", async () => {
    const user = userEvent.setup();
    localStorage.setItem(MIGRATED_KEY, "1");
    vi.mocked(platformApi.listManagedProjects)
      .mockResolvedValueOnce(["/work/initial"])
      .mockResolvedValueOnce(["/work/added-by-cli"]);
    vi.mocked(platformApi.inspectProject).mockImplementation(async (path) => ({
      path,
      name: path.split("/").pop() ?? "project",
      is_git: true,
      branch: "main",
      status: "up_to_date",
      installed_version: "2027-01-02.1",
      bundled_version: "2027-01-02.1",
    }));

    render(<ProjectsGovernancePage />);
    expect(await screen.findByText("/work/initial")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "projects.refresh" }));

    expect(await screen.findByText("/work/added-by-cli")).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.queryByText("/work/initial")).not.toBeInTheDocument();
    });
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")).toEqual([
      "/work/added-by-cli",
    ]);
  });
});
