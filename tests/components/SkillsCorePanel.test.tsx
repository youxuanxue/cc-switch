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
import { describe, expect, it, vi } from "vitest";

import SkillsCorePanel, {
  type SkillsCorePanelHandle,
} from "@/components/skills/SkillsCorePanel";
import { toast } from "@/lib/toast";
import { settingsApi, skillsApi } from "@/lib/api";
import { skillsCoreApi, type SkillsCoreDoctor } from "@/lib/api/skillsCore";
import {
  platformApi,
  type PlatformDoctor,
  type PlatformPlan,
} from "@/lib/api/platform";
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
      doctor: vi.fn().mockResolvedValue({
        schema: 1,
        pending_operation: null,
        checks: [],
        writer_evidence: [],
        service: {},
      }),
      recover: vi.fn(),
      approve: vi.fn(),
      apply: vi.fn(),
      saveProfileDialog: vi.fn(),
      exportProfile: vi.fn(),
    },
  };
});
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
      agentsRemove: vi.fn(),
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

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("SkillsCorePanel first open labels", () => {
  async function findAgentSelection() {
    const group = await screen.findByRole("group", {
      name: i18n.t("skills.core.firstOpenTitle"),
    });
    return within(group);
  }

  it("shows product names instead of raw tokens", async () => {
    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);

    const agents = await findAgentSelection();
    expect(agents.getByText("Claude")).toBeInTheDocument();
    expect(agents.getByText("Cursor")).toBeInTheDocument();
    expect(agents.getByText("Grok Build")).toBeInTheDocument();
    expect(agents.queryByText("Claude / Cursor")).not.toBeInTheDocument();
    expect(agents.queryByText("claude-cursor")).not.toBeInTheDocument();
    expect(agents.queryByText("grokbuild")).not.toBeInTheDocument();
  });

  it("shows one product sentence so a candidate can be decided", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);

    const agents = await findAgentSelection();
    fireEvent.click(agents.getByText("Pi"));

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
    const agents = await findAgentSelection();
    const claude = agents.getByRole("checkbox", { name: "Claude" });
    const cursor = agents.getByRole("checkbox", { name: "Cursor" });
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
    const openDirButton = await screen.findByRole("button", {
      name: zh.skillsPage.openDir,
    });
    fireEvent.click(openDirButton);
    expect(openDir).toHaveBeenCalledWith("demo");
    await waitFor(() => expect(openDirButton).toBeEnabled());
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

  it("keeps production recovery usable when legacy doctor fails, with an independent retry", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    const recoveredLegacy = {
      ...(await skillsCoreApi.doctor()),
      open: false,
    };
    vi.mocked(skillsCoreApi.doctor)
      .mockRejectedValueOnce(new Error("legacy doctor failed"))
      .mockResolvedValueOnce(recoveredLegacy);
    const pendingDoctor: PlatformDoctor = {
      schema: 1,
      pending_operation: {
        operation_id: "operation-legacy-independent",
        plan_digest: "plan-original",
        action: "profile.restore",
        stage: "staged",
      },
      checks: [],
      writer_evidence: [],
      service: {},
    };
    vi.mocked(platformApi.doctor).mockResolvedValue(pendingDoctor);
    const recoveryPlan: PlatformPlan = {
      schema: 1,
      action: "recover",
      plan_digest: "plan-legacy-independent",
      device: "device-a",
      prestate_digest: "prestate-a",
      implementation_digest: "implementation-a",
      release: { version: "1", digest: "release", path: "/release" },
      governance: {
        version: "1",
        digest: "governance",
        generator_contract: "generator-v1",
        legacy_gitlink: "gitlink",
        path: "/governance",
      },
      project: { id: "project", lock_digest: "lock", path: "/project" },
      profile: { id: "profile", digest: "profile", path: "/profile.json" },
      targets: [],
      target_refs: [],
      conflicts: [],
      writer_evidence: [],
      risk_level: "r3",
      risk_summary: "Recovery requires explicit approval.",
      steps: [],
      recovery: {
        operation_id: "operation-legacy-independent",
        direction: "rollback",
      },
    };
    vi.mocked(platformApi.recover).mockResolvedValue(recoveryPlan);

    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);

    expect(await screen.findByText(/legacy doctor failed/)).toBeVisible();
    expect(
      screen.getByRole("heading", { name: "生产接管" }),
    ).toBeInTheDocument();
    expect(
      screen.getByText("operation-legacy-independent"),
    ).toBeInTheDocument();
    await fireEvent.change(screen.getByLabelText("恢复方向"), {
      target: { value: "rollback" },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "预览恢复计划（只读）" }),
    );
    expect(
      await screen.findByText("plan-legacy-independent", { selector: "code" }),
    ).toBeVisible();
    expect(platformApi.recover).toHaveBeenCalledWith({
      operation_id: "operation-legacy-independent",
      direction: "rollback",
    });

    fireEvent.click(screen.getByRole("button", { name: zh.common.retry }));
    expect(await findAgentSelection()).toBeDefined();
    expect(screen.queryByText(/legacy doctor failed/)).toBeNull();
    expect(
      screen.getByText("operation-legacy-independent"),
    ).toBeInTheDocument();
  });

  it("blocks Platform during a legacy write and releases both sides after failure", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    const current: SkillsCoreDoctor = {
      schema: 1,
      open: true,
      follow_catalog: true,
      catalog_ref: { repo: "fixture/catalog", revision: "fixture" },
      in_use_agents: ["claude"],
      library: [],
      projections: [],
      foreign: [],
      broken: [],
      duplicate: [],
      legacy_writers_stopped: [],
      reload: [],
    };
    const removal = deferred<SkillsCoreDoctor>();
    vi.mocked(skillsCoreApi.doctor).mockResolvedValue(current);
    vi.mocked(skillsCoreApi.agentsRemove).mockReturnValue(removal.promise);
    vi.mocked(platformApi.saveProfileDialog).mockResolvedValue(
      "/tmp/profile.json",
    );
    vi.mocked(platformApi.exportProfile).mockResolvedValue({
      profile: {
        id: "portable-profile-v1",
        digest: "exported-after-legacy-failure",
        path: "/tmp/profile.json",
      },
    });

    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);
    const remove = await screen.findByRole("button", {
      name: zh.skills.core.remove,
    });
    fireEvent.click(
      screen.getByRole("button", { name: "选择 profile 输出路径" }),
    );
    await screen.findByText("/tmp/profile.json", { selector: "code" });
    fireEvent.click(
      screen.getByRole("checkbox", {
        name: "我批准将此 profile 写入所选输出路径。",
      }),
    );
    const exportButton = screen.getByRole("button", { name: "导出 profile" });

    fireEvent.click(remove);
    expect(skillsCoreApi.agentsRemove).toHaveBeenCalledWith("claude");
    expect(exportButton).toBeDisabled();
    fireEvent.click(exportButton);
    fireEvent.click(remove);
    expect(platformApi.exportProfile).not.toHaveBeenCalled();
    expect(skillsCoreApi.agentsRemove).toHaveBeenCalledTimes(1);

    removal.reject(new Error("legacy remove failed"));
    await waitFor(() => expect(exportButton).toBeEnabled());
    expect(toast.error).toHaveBeenCalledWith("Error: legacy remove failed");

    fireEvent.click(exportButton);
    expect(
      await screen.findByText("exported-after-legacy-failure", {
        selector: "code",
      }),
    ).toBeVisible();
    expect(platformApi.exportProfile).toHaveBeenCalledTimes(1);
  });

  it("blocks a stale legacy entry during Platform export and recovers after failure", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    const current: SkillsCoreDoctor = {
      schema: 1,
      open: true,
      follow_catalog: true,
      catalog_ref: { repo: "fixture/catalog", revision: "fixture" },
      in_use_agents: ["claude"],
      library: [],
      projections: [],
      foreign: [],
      broken: [],
      duplicate: [],
      legacy_writers_stopped: [],
      reload: [],
    };
    const exportPending =
      deferred<Awaited<ReturnType<typeof platformApi.exportProfile>>>();
    vi.mocked(skillsCoreApi.doctor).mockResolvedValue(current);
    vi.mocked(skillsCoreApi.sync).mockResolvedValue(current);
    vi.mocked(platformApi.saveProfileDialog).mockResolvedValue(
      "/tmp/profile.json",
    );
    vi.mocked(platformApi.exportProfile).mockReturnValue(exportPending.promise);
    const ref = createRef<SkillsCorePanelHandle>();

    render(<SkillsCorePanel ref={ref} onOpenDiscovery={() => undefined} />);
    const remove = await screen.findByRole("button", {
      name: zh.skills.core.remove,
    });
    const staleSyncNow = ref.current!.syncNow;
    fireEvent.click(
      screen.getByRole("button", { name: "选择 profile 输出路径" }),
    );
    await screen.findByText("/tmp/profile.json", { selector: "code" });
    fireEvent.click(
      screen.getByRole("checkbox", {
        name: "我批准将此 profile 写入所选输出路径。",
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "导出 profile" }));
    expect(platformApi.exportProfile).toHaveBeenCalledTimes(1);
    expect(remove).toBeDisabled();

    await act(async () => staleSyncNow());
    fireEvent.click(remove);
    expect(skillsCoreApi.sync).not.toHaveBeenCalled();
    expect(skillsCoreApi.agentsRemove).not.toHaveBeenCalled();

    exportPending.reject(new Error("platform export failed"));
    expect(await screen.findByText("platform export failed")).toBeVisible();
    await waitFor(() => expect(remove).toBeEnabled());

    await act(async () => staleSyncNow());
    expect(skillsCoreApi.sync).toHaveBeenCalledWith(false);
  });

  it("reloads SkillsCorePanel doctor after PlatformPanel recovery settles", async () => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    const initialDoctor: SkillsCoreDoctor = {
      schema: 1,
      open: true,
      follow_catalog: false,
      catalog_ref: { repo: "fixture/catalog", revision: "fixture" },
      in_use_agents: ["claude"],
      library: [],
      projections: [],
      foreign: [],
      broken: [],
      duplicate: [],
      legacy_writers_stopped: [],
      reload: [],
    };
    const refreshedDoctor: SkillsCoreDoctor = {
      ...initialDoctor,
      follow_catalog: true,
    };
    const pendingDoctor: PlatformDoctor = {
      schema: 1,
      pending_operation: {
        operation_id: "op-recover-1",
        plan_digest: "plan-before",
        action: "profile.restore",
        stage: "writes_complete",
      },
      checks: [],
      writer_evidence: [],
      service: {},
    };
    const recoveryPlan: PlatformPlan = {
      schema: 1,
      action: "recover",
      plan_digest: "recovery-plan-1",
      device: "device-a",
      prestate_digest: "prestate-a",
      implementation_digest: "impl-a",
      release: { version: "1.0.0", digest: "rel", path: "/release" },
      governance: {
        version: "1.0.0",
        digest: "gov",
        generator_contract: "gen-v1",
        legacy_gitlink: "gitlink",
        path: "/gov",
      },
      project: { id: "proj", lock_digest: "lock", path: "/proj" },
      profile: null,
      targets: ["claude"],
      target_refs: [],
      conflicts: [],
      writer_evidence: [],
      risk_level: "r3",
      risk_summary: "Recovery plan",
      steps: [],
      recovery: {
        operation_id: "op-recover-1",
        direction: "rollback",
      },
    };
    const grant = {
      id: "nonce-recover-1",
      plan_digest: "recovery-plan-1",
      device: "device-a",
      action: "recover",
      prestate_digest: "prestate-a",
      implementation_digest: "impl-a",
      expires_at: "2026-12-17T12:05:00Z",
      nonce: "nonce-recover-1",
    };

    vi.mocked(skillsCoreApi.doctor)
      .mockReset()
      .mockResolvedValueOnce(initialDoctor)
      .mockResolvedValue(refreshedDoctor);
    vi.mocked(platformApi.doctor)
      .mockReset()
      .mockResolvedValueOnce(pendingDoctor)
      .mockResolvedValue({
        ...pendingDoctor,
        pending_operation: null,
      });
    vi.mocked(platformApi.recover)
      .mockReset()
      .mockResolvedValueOnce(recoveryPlan)
      .mockResolvedValueOnce({
        status: "recovered",
        plan_digest: "recovery-plan-1",
        operation_id: "op-recover-1",
        verification: [],
      });
    vi.mocked(platformApi.approve).mockReset().mockResolvedValue({ grant });

    render(<SkillsCorePanel onOpenDiscovery={() => undefined} />);
    await screen.findByText("op-recover-1", { selector: "code" });
    expect(skillsCoreApi.doctor).toHaveBeenCalledTimes(1);

    fireEvent.change(screen.getByLabelText("恢复方向"), {
      target: { value: "rollback" },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "预览恢复计划（只读）" }),
    );
    await screen.findByText("recovery-plan-1", { selector: "code" });

    fireEvent.click(screen.getByRole("button", { name: "批准当前 digest" }));
    await screen.findByText("已取得当前精确计划的一次性 grant。");

    fireEvent.click(screen.getByRole("button", { name: "执行恢复" }));
    await waitFor(() => expect(skillsCoreApi.doctor).toHaveBeenCalledTimes(2));
  });
});
