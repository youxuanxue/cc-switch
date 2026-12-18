import { createRef } from "react";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import i18n from "i18next";
import { beforeEach, describe, expect, it, vi } from "vitest";

import SkillsCorePanel, {
  type SkillsCorePanelHandle,
} from "@/components/skills/SkillsCorePanel";
import { skillsApi } from "@/lib/api";
import { skillsCoreApi, type SkillsCoreDoctor } from "@/lib/api/skillsCore";
import { platformApi, type BundledPlatformCatalog } from "@/lib/api/platform";
import zh from "@/i18n/locales/zh.json";

vi.mock("@/lib/toast", () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}));

vi.mock("@/lib/api/platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/api/platform")>();
  return {
    ...actual,
    platformApi: {
      ...actual.platformApi,
      bundledSkills: vi.fn(),
      installBundledSkills: vi.fn(),
      syncGlobalClaudeMd: vi.fn(),
    },
  };
});

vi.mock("@/lib/api/skillsCore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/api/skillsCore")>();
  return {
    ...actual,
    skillsCoreApi: {
      ...actual.skillsCoreApi,
      doctor: vi.fn(),
      open: vi.fn(),
      agentsAdd: vi.fn(),
      agentsRemove: vi.fn(),
      followCatalog: vi.fn(),
      sync: vi.fn(),
      importPaths: vi.fn(),
      upgrade: vi.fn(),
      uninstall: vi.fn(),
    },
  };
});

vi.mock("@/lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/api")>();
  return {
    ...actual,
    settingsApi: {
      ...actual.settingsApi,
      selectConfigDirectory: vi.fn(),
    },
    skillsApi: {
      ...actual.skillsApi,
      openSkillDir: vi.fn(),
      openZipFileDialog: vi.fn(),
    },
  };
});

const closedDoctor: SkillsCoreDoctor = {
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
};

const openDoctor: SkillsCoreDoctor = {
  ...closedDoctor,
  open: true,
  in_use_agents: ["claude", "cursor"],
  library: [
    {
      name: "xj-review",
      provenance: "local-draft",
      behind_catalog: false,
    },
  ],
  projections: [
    { agent: "claude", aligned: true, skill_count: 1, description_chars: 100 },
    { agent: "cursor", aligned: true, skill_count: 1, description_chars: 100 },
  ],
};

const bundledCatalog: BundledPlatformCatalog = {
  platform_root: "/offline/platform",
  library_root: "/home/test/.cc-switch/skills",
  installed_agents: ["claude", "cursor", "workbuddy-ai"],
  global_claude_md_synced: true,
  skills: [
    {
      name: "xj-review",
      path: "xj-review",
      description: "Code review",
      installed: true,
    },
    {
      name: "clash-overlay",
      path: "clash-overlay",
      description: "Go/Cargo cache boundary",
      installed: false,
    },
  ],
};

describe("SkillsCorePanel", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    void i18n.changeLanguage("zh");
    vi.mocked(skillsCoreApi.doctor).mockResolvedValue(closedDoctor);
    vi.mocked(platformApi.bundledSkills).mockResolvedValue(bundledCatalog);
    vi.mocked(platformApi.syncGlobalClaudeMd).mockResolvedValue(true);
  });

  it("shows only installed AI tools with sidebar SSOT names and opens on first toggle", async () => {
    vi.mocked(skillsCoreApi.open).mockResolvedValue(openDoctor);
    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);

    const group = await screen.findByRole("group", {
      name: zh.skills.core.inUse,
    });
    expect(within(group).getByText("Claude Code")).toBeInTheDocument();
    expect(within(group).getByText("Cursor")).toBeInTheDocument();
    expect(within(group).getByText("WorkBuddy AI")).toBeInTheDocument();
    expect(within(group).queryByText("OpenCode")).not.toBeInTheDocument();

    fireEvent.click(within(group).getByText("Claude Code"));
    await waitFor(() => {
      expect(skillsCoreApi.open).toHaveBeenCalledWith(["claude"], []);
    });
  });

  it("installs bundled skills and syncs ~/.claude/CLAUDE.md when unsynced", async () => {
    vi.mocked(skillsCoreApi.doctor).mockResolvedValue(openDoctor);
    vi.mocked(platformApi.bundledSkills).mockResolvedValue({
      ...bundledCatalog,
      global_claude_md_synced: false,
    });
    vi.mocked(platformApi.installBundledSkills).mockResolvedValue(openDoctor);

    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);

    const syncBtn = await screen.findByRole("button", { name: "立即同步" });
    fireEvent.click(syncBtn);
    await waitFor(() => {
      expect(platformApi.syncGlobalClaudeMd).toHaveBeenCalledTimes(1);
    });

    const installAll = await screen.findByRole("button", {
      name: /一键启用全部内置/,
    });
    fireEvent.click(installAll);
    await waitFor(() => {
      expect(platformApi.installBundledSkills).toHaveBeenCalledWith([
        "clash-overlay",
      ]);
    });
  });

  it("opens skill dir, uninstalls, and imports zip/folder through Core", async () => {
    vi.mocked(skillsCoreApi.doctor).mockResolvedValue(openDoctor);
    vi.mocked(skillsCoreApi.uninstall).mockResolvedValue({
      ...openDoctor,
      library: [],
    });
    vi.mocked(skillsApi.openZipFileDialog).mockResolvedValue("/tmp/a.zip");
    vi.mocked(skillsCoreApi.importPaths).mockResolvedValue(openDoctor);
    const ref = createRef<SkillsCorePanelHandle>();

    render(<SkillsCorePanel ref={ref} onOpenDiscovery={() => undefined} />);

    fireEvent.click(
      await screen.findByRole("button", { name: zh.skillsPage.openDir }),
    );
    await waitFor(() => {
      expect(skillsApi.openSkillDir).toHaveBeenCalledWith("xj-review");
    });

    fireEvent.click(
      screen.getByRole("button", { name: zh.skills.installFromZip.button }),
    );
    await waitFor(() => {
      expect(skillsCoreApi.importPaths).toHaveBeenCalledWith(["/tmp/a.zip"]);
    });

    fireEvent.click(screen.getByRole("button", { name: zh.skills.uninstall }));
    await waitFor(() => {
      expect(skillsCoreApi.uninstall).toHaveBeenCalledWith(["xj-review"]);
    });

    await act(async () => ref.current?.syncNow());
  });

  it("retries doctor cleanly after an initial failure", async () => {
    vi.mocked(skillsCoreApi.doctor)
      .mockRejectedValueOnce(new Error("doctor failed"))
      .mockResolvedValueOnce(openDoctor);

    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);
    expect(await screen.findByText(/doctor failed/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: zh.common.retry }));
    expect(await screen.findByText(/本机已安装的 AI 工具/)).toBeInTheDocument();
  });
});
