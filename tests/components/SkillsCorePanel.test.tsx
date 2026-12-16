import { createRef } from "react";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import i18n from "i18next";
import { describe, expect, it, vi } from "vitest";

import SkillsCorePanel, {
  type SkillsCorePanelHandle,
} from "@/components/skills/SkillsCorePanel";
import { toast } from "@/lib/toast";
import { settingsApi, skillsApi } from "@/lib/api";
import { skillsCoreApi, type SkillsCoreDoctor } from "@/lib/api/skillsCore";
import zh from "@/i18n/locales/zh.json";

vi.mock("@/lib/toast", () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}));
const queries = vi.hoisted(() => ({
  useDiscoverableSkills: vi.fn(),
  useSkillRepos: vi.fn(),
}));
vi.mock("@/hooks/useSkills", () => queries);

vi.mock("@/lib/api/skillsCore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/api/skillsCore")>();
  return {
    ...actual,
    skillsCoreApi: {
      ...actual.skillsCoreApi,
      sync: vi.fn(),
      importPaths: vi.fn(),
      open: vi.fn(),
      doctor: vi.fn().mockResolvedValue({
        schema: 1,
        open: false,
        follow_catalog: true,
        catalog_ref: { repo: "", revision: "" },
        in_use_agents: [],
        library: [],
        projections: [],
        foreign: [],
        broken: [],
        duplicate: [],
        legacy_writers_stopped: [],
        reload: [],
      }),
      previewOpen: vi.fn().mockResolvedValue({
        candidates: [
          {
            name: "git-worktree-submodule",
            provenance: "catalog-managed",
            description: "ignored when curated",
          },
          {
            name: "unknown-local",
            provenance: "local-draft",
            description: "Do a one-off thing",
          },
        ],
        conflicts: [],
      }),
      upgrade: vi.fn().mockResolvedValue({
        schema: 1,
        open: false,
        follow_catalog: true,
        catalog_ref: { repo: "", revision: "" },
        in_use_agents: [],
        library: [],
        projections: [],
        foreign: [],
        broken: [],
        duplicate: [],
        legacy_writers_stopped: [],
        reload: [],
      }),
      uninstall: vi.fn().mockResolvedValue({
        schema: 1,
        open: false,
        follow_catalog: true,
        catalog_ref: { repo: "", revision: "" },
        in_use_agents: [],
        library: [],
        projections: [],
        foreign: [],
        broken: [],
        duplicate: [],
        legacy_writers_stopped: [],
        reload: [],
      }),
    },
  };
});

describe("SkillsCorePanel first open labels", () => {
  it("shows product names instead of raw tokens", async () => {
    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);

    await waitFor(() => {
      expect(screen.getByText("Claude")).toBeInTheDocument();
    });
    expect(screen.getByText("Cursor")).toBeInTheDocument();
    expect(screen.getByText("Grok Build")).toBeInTheDocument();
    expect(screen.queryByText("Claude / Cursor")).not.toBeInTheDocument();
    expect(screen.queryByText("claude-cursor")).not.toBeInTheDocument();
    expect(screen.queryByText("grokbuild")).not.toBeInTheDocument();
  });

  it("shows one product sentence so a candidate can be decided", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);

    await waitFor(() => {
      expect(screen.getByText("Pi")).toBeInTheDocument();
    });
    fireEvent.click(screen.getByText("Pi"));

    await waitFor(() => {
      expect(skillsCoreApi.previewOpen).toHaveBeenCalledWith(["pi"]);
    });
    expect(
      screen.getByText("在含 submodule 的仓库里，统一帮 Agent 建和切工作区。"),
    ).toBeInTheDocument();
    expect(screen.getByText("Do a one-off thing")).toBeInTheDocument();
    expect(screen.queryByText("工作")).not.toBeInTheDocument();
    expect(screen.queryByText("何时不要")).not.toBeInTheDocument();
    expect(screen.queryByText("进台后果")).not.toBeInTheDocument();
    expect(screen.queryByText("local-draft")).not.toBeInTheDocument();
    expect(screen.queryByText("ignored when curated")).not.toBeInTheDocument();
  });

  it("upgrades skills that are behind the catalog", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    const behindDoctor = {
      schema: 1,
      open: true,
      follow_catalog: false,
      catalog_ref: { repo: "agent-skills", revision: "abc" },
      in_use_agents: ["pi"],
      library: [
        {
          name: "host-clean",
          provenance: "catalog-managed",
          behind_catalog: true,
        },
      ],
      projections: [],
      foreign: [],
      broken: [],
      duplicate: [],
      legacy_writers_stopped: [],
      reload: [],
    } as never;
    vi.mocked(skillsCoreApi.doctor).mockResolvedValueOnce(behindDoctor);
    vi.mocked(skillsCoreApi.upgrade).mockResolvedValueOnce(behindDoctor);

    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);

    await waitFor(() => {
      expect(screen.getByText("host-clean")).toBeInTheDocument();
    });
    expect(
      screen.getByRole("button", { name: "全部升级" }),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "升级" }));
    await waitFor(() => {
      expect(skillsCoreApi.upgrade).toHaveBeenCalledWith("host-clean");
    });
    fireEvent.click(screen.getByRole("button", { name: "全部升级" }));
    await waitFor(() => {
      expect(skillsCoreApi.upgrade).toHaveBeenCalledWith();
    });
  });

  it("keeps Claude and Cursor independent and opens only the explicitly selected agents", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    const closed = await skillsCoreApi.doctor();
    vi.mocked(skillsCoreApi.open).mockResolvedValueOnce({
      ...closed,
      open: true,
      in_use_agents: ["cursor"],
    });
    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);
    const claude = await screen.findByRole("checkbox", { name: "Claude" });
    const cursor = screen.getByRole("checkbox", { name: "Cursor" });
    expect(claude).not.toBeChecked();
    expect(cursor).not.toBeChecked();
    fireEvent.click(cursor);
    await screen.findByText("unknown-local");
    expect(claude).not.toBeChecked();
    expect(skillsCoreApi.previewOpen).toHaveBeenLastCalledWith(["cursor"]);
    fireEvent.click(screen.getByRole("button", { name: zh.skills.core.open }));
    await waitFor(() =>
      expect(skillsCoreApi.open).toHaveBeenCalledWith(["cursor"], []),
    );
    await screen.findByText(zh.skills.core.inUse);
    expect(queries.useDiscoverableSkills).not.toHaveBeenCalled();
    expect(queries.useSkillRepos).not.toHaveBeenCalled();
  });

  it("opens the selected library folder and resyncs through Core, reporting failed projections", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    const current: SkillsCoreDoctor = {
      ...(await skillsCoreApi.doctor()),
      open: true,
      in_use_agents: ["cursor"],
      library: [
        { name: "demo", provenance: "local-draft", behind_catalog: false },
      ],
      projections: [
        {
          agent: "cursor",
          aligned: true,
          skill_count: 1,
          description_chars: 8,
        },
      ],
    };
    vi.mocked(skillsCoreApi.doctor).mockResolvedValueOnce(current);
    vi.mocked(skillsCoreApi.sync)
      .mockResolvedValueOnce(current)
      .mockResolvedValueOnce({
        ...current,
        projections: [{ ...current.projections[0], aligned: false }],
        broken: ["cursor/demo"],
      });
    const openDir = vi
      .spyOn(skillsApi, "openSkillDir")
      .mockResolvedValue(undefined);
    const legacy = vi.spyOn(skillsApi, "resyncToApps");
    const ref = createRef<SkillsCorePanelHandle>();
    render(<SkillsCorePanel ref={ref} onOpenDiscovery={() => undefined} />);
    fireEvent.click(
      await screen.findByRole("button", { name: zh.skillsPage.openDir }),
    );
    expect(openDir).toHaveBeenCalledWith("demo");
    await act(async () => ref.current!.syncNow());
    expect(skillsCoreApi.sync).toHaveBeenCalledWith(false);
    expect(toast.success).toHaveBeenCalledWith(
      zh.skills.storageSheet.resyncDone,
      { closeButton: true },
    );
    await act(async () => ref.current!.syncNow());
    expect(toast.warning).toHaveBeenCalledWith(
      expect.stringContaining("Cursor"),
      expect.objectContaining({ description: "cursor/demo" }),
    );
    expect(toast.success).toHaveBeenCalledTimes(1);
    expect(legacy).not.toHaveBeenCalled();
    openDir.mockRestore();
    legacy.mockRestore();
  });

  it("imports a folder or ZIP through Core only, and reports a failed batch without replacing the library", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    const current = {
      ...(await skillsCoreApi.doctor()),
      open: true,
      in_use_agents: ["cursor"],
    };
    const imported = {
      ...current,
      library: [
        { name: "from-zip", provenance: "local-draft", behind_catalog: false },
      ],
    };
    vi.mocked(skillsCoreApi.doctor)
      .mockResolvedValueOnce(current)
      .mockResolvedValueOnce(imported);
    vi.mocked(skillsCoreApi.importPaths)
      .mockResolvedValueOnce(imported)
      .mockRejectedValueOnce("duplicate: from-zip")
      .mockResolvedValueOnce(imported);
    const zip = vi
      .spyOn(skillsApi, "openZipFileDialog")
      .mockResolvedValue("/tmp/bundle.zip");
    const folder = vi
      .spyOn(settingsApi, "selectConfigDirectory")
      .mockResolvedValue("/tmp/draft");
    const legacy = vi.spyOn(skillsApi, "installFromZip");
    const ref = createRef<SkillsCorePanelHandle>();
    render(<SkillsCorePanel ref={ref} onOpenDiscovery={() => undefined} />);
    const button = await screen.findByRole("button", {
      name: zh.skills.installFromZip.button,
    });
    fireEvent.click(button);
    expect(await screen.findByText("from-zip")).toBeVisible();
    expect(skillsCoreApi.importPaths).toHaveBeenCalledWith(["/tmp/bundle.zip"]);
    fireEvent.click(button);
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith("duplicate: from-zip"),
    );
    expect(screen.getByText("from-zip")).toBeVisible();
    await act(async () => ref.current!.openImport());
    expect(skillsCoreApi.importPaths).toHaveBeenCalledWith(["/tmp/draft"]);
    expect(legacy).not.toHaveBeenCalled();
    zip.mockRestore();
    folder.mockRestore();
    legacy.mockRestore();
  });
});
