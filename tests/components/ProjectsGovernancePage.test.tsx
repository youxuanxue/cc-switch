import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import ProjectsGovernancePage from "@/components/projects/ProjectsGovernancePage";
import { settingsApi } from "@/lib/api";
import { platformApi } from "@/lib/api/platform";

vi.mock("@/lib/api", () => ({
  settingsApi: {
    selectConfigDirectory: vi.fn(),
  },
}));

vi.mock("@/lib/api/platform", () => ({
  platformApi: {
    inspectProject: vi.fn(),
    applyProject: vi.fn(),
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

describe("ProjectsGovernancePage", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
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
});
