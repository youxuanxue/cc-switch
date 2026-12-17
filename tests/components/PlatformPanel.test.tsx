import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import i18n from "i18next";
import { beforeEach, describe, expect, it, vi } from "vitest";

import PlatformPanel from "@/components/skills/PlatformPanel";
import zh from "@/i18n/locales/zh.json";
import { settingsApi } from "@/lib/api";
import {
  platformApi,
  type PlatformDoctor,
  type PlatformGrant,
  type PlatformOperationResult,
  type PlatformPlan,
} from "@/lib/api/platform";

vi.mock("@/lib/api/platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/api/platform")>();
  return {
    ...actual,
    platformApi: {
      openProfileDialog: vi.fn(),
      saveProfileDialog: vi.fn(),
      exportProfile: vi.fn(),
      plan: vi.fn(),
      approve: vi.fn(),
      apply: vi.fn(),
      recover: vi.fn(),
      doctor: vi.fn(),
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
      openFileDialog: vi.fn(),
    },
  };
});

const paths = {
  release: "/offline/release",
  governance: "/offline/release/governance",
  project: "/work/project",
  profile: "/offline/profile.json",
  catalog: "/offline/frozen-catalog.json",
  exportOutput: "/offline/exported-profile.json",
};

const refs = {
  release: { version: "1.0.0", digest: "release-a", path: paths.release },
  governance: {
    version: "3.0.0",
    digest: "governance-a",
    generator_contract: "generator-v1",
    legacy_gitlink: "gitlink-a",
    path: paths.governance,
  },
  project: {
    id: "project-a",
    path: paths.project,
  },
  profile: {
    id: "profile-a",
    digest: "profile-digest-a",
    path: paths.profile,
  },
};

const basePlan: PlatformPlan = {
  schema: 1,
  action: "profile.restore",
  plan_digest: "plan-a",
  device: "device-a",
  prestate_digest: "prestate-a",
  implementation_digest: "implementation-a",
  release: refs.release,
  governance: null,
  project: null,
  profile: refs.profile,
  targets: ["claude"],
  target_refs: [{ agent: "claude", path: "/home/test/.claude/skills" }],
  risk_level: "r3",
  risk_summary: "Only this exact plan may be applied.",
  steps: [
    {
      id: "step-1",
      operation: "profile.restore",
      target: "/home/test/.claude/skills",
      description: "Restore the approved portable profile.",
      risk: "r3",
    },
  ],
};

const baseDoctor: PlatformDoctor = {
  schema: 1,
  pending_operation: null,
  checks: [
    {
      id: "package-proof",
      status: "passed",
      summary: "包内容一致",
      evidence: "sha256-tree-v1",
    },
  ],
  writer_evidence: [],
  service: { pending_operations: [] },
};

function grantFor(planDigest: string, nonce = "nonce-1"): PlatformGrant {
  return {
    id: nonce,
    plan_digest: planDigest,
    device: "device-a",
    action: "profile.restore",
    prestate_digest: "prestate-a",
    implementation_digest: "implementation-a",
    expires_at: "2026-12-17T12:05:00Z",
    nonce,
  };
}

function resultFor(planDigest: string): PlatformOperationResult {
  return {
    status: "applied",
    plan_digest: planDigest,
    operation_id: "operation-applied",
    verification: [
      { id: "target", status: "passed", summary: "目标态核对通过" },
    ],
  };
}

const api = {
  openProfileDialog: vi.mocked(platformApi.openProfileDialog),
  saveProfileDialog: vi.mocked(platformApi.saveProfileDialog),
  exportProfile: vi.mocked(platformApi.exportProfile),
  plan: vi.mocked(platformApi.plan),
  approve: vi.mocked(platformApi.approve),
  apply: vi.mocked(platformApi.apply),
  recover: vi.mocked(platformApi.recover),
  doctor: vi.mocked(platformApi.doctor),
};
const dialogs = {
  directory: vi.mocked(settingsApi.selectConfigDirectory),
  sqlFile: vi.mocked(settingsApi.openFileDialog),
};

function renderPanel() {
  return render(
    <PlatformPanel
      targets={[
        { id: "claude", label: "Claude" },
        { id: "cursor", label: "Cursor" },
      ]}
    />,
  );
}

function fillIdentities(includeProfile = true) {
  const values = includeProfile
    ? ([
        ["Release 版本", "1.0.0"],
        ["Release digest", "release-a"],
        ["Profile ID", "profile-a"],
        ["Profile digest", "profile-digest-a"],
      ] as const)
    : ([
        ["Release 版本", "1.0.0"],
        ["Release digest", "release-a"],
        ["Governance 版本", "3.0.0"],
        ["Governance digest", "governance-a"],
        ["生成器契约", "generator-v1"],
        ["旧 gitlink", "gitlink-a"],
        ["Project ID", "project-a"],
      ] as const);
  for (const [label, value] of values) {
    fireEvent.change(screen.getByLabelText(label), { target: { value } });
  }
}

async function selectLocalArtifacts(includeProfile = true) {
  const dirPickers = includeProfile
    ? ([["选择 Release 目录", paths.release]] as const)
    : ([
        ["选择 Release 目录", paths.release],
        ["选择 Governance 目录", paths.governance],
        ["选择 Project 目录", paths.project],
      ] as const);
  for (const [button, path] of dirPickers) {
    fireEvent.click(screen.getByRole("button", { name: button }));
    await screen.findByText(path, { selector: "code" });
  }
  if (includeProfile) {
    fireEvent.click(screen.getByRole("button", { name: "选择 profile 文件" }));
    await screen.findByText(paths.profile, { selector: "code" });
  }
  fillIdentities(includeProfile);
}

async function createPlan(expectedDigest = basePlan.plan_digest) {
  await selectLocalArtifacts();
  fireEvent.click(screen.getByRole("checkbox", { name: "Claude" }));
  fireEvent.click(screen.getByRole("button", { name: "生成只读计划" }));
  await screen.findByText(expectedDigest, { selector: "code" });
}

describe("PlatformPanel", () => {
  beforeEach(() => {
    i18n.addResourceBundle("zh", "translation", zh, true, true);
    api.openProfileDialog.mockReset().mockResolvedValue(paths.profile);
    api.saveProfileDialog.mockReset().mockResolvedValue(paths.exportOutput);
    api.exportProfile.mockReset().mockResolvedValue({
      profile: {
        id: "portable-profile-v1",
        digest: "exported-profile-digest",
        path: paths.exportOutput,
      },
    });
    api.plan.mockReset().mockResolvedValue(basePlan);
    api.approve.mockReset().mockResolvedValue({ grant: grantFor("plan-a") });
    api.apply.mockReset().mockResolvedValue(resultFor("plan-a"));
    api.recover.mockReset();
    api.doctor.mockReset().mockResolvedValue(baseDoctor);
    dialogs.directory
      .mockReset()
      .mockResolvedValueOnce(paths.release)
      .mockResolvedValueOnce(paths.governance)
      .mockResolvedValueOnce(paths.project);
    dialogs.sqlFile.mockReset();
  });

  it("selects real dialog paths, plans without target overrides, approves and applies", async () => {
    renderPanel();
    await screen.findByText("包内容一致");
    expect(api.apply).not.toHaveBeenCalled();

    await createPlan();
    expect(dialogs.directory).toHaveBeenCalledTimes(1);
    expect(api.openProfileDialog).toHaveBeenCalledTimes(1);
    expect(dialogs.sqlFile).not.toHaveBeenCalled();
    expect(api.plan).toHaveBeenCalledWith({
      release: refs.release,
      governance: null,
      project: null,
      profile: refs.profile,
      targets: ["claude"],
      action: "profile_restore",
    });
    expect(api.plan.mock.calls[0][0]).not.toHaveProperty("target_paths");
    expect(api.apply).not.toHaveBeenCalled();
    expect(
      screen.getByText("/home/test/.claude/skills", { selector: "code" }),
    ).toBeVisible();

    fireEvent.click(screen.getByRole("button", { name: "批准当前 digest" }));
    await screen.findByText("已取得当前精确计划的一次性 grant。");
    expect(api.approve).toHaveBeenCalledWith({ plan_digest: "plan-a" });
    expect(api.apply).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "显式执行精确计划" }));
    await screen.findByText("applied");
    expect(api.apply).toHaveBeenCalledWith({
      plan_digest: "plan-a",
      grant: grantFor("plan-a"),
    });
    expect(api.recover).not.toHaveBeenCalled();
  });

  it("discards the grant when plan inputs change and requires reapproval", async () => {
    const nextPlan = {
      ...basePlan,
      plan_digest: "plan-b",
      release: { ...refs.release, version: "2.0.0", digest: "release-b" },
    };
    api.plan
      .mockReset()
      .mockResolvedValueOnce(basePlan)
      .mockResolvedValueOnce(nextPlan);
    api.approve
      .mockReset()
      .mockResolvedValueOnce({ grant: grantFor("plan-a") })
      .mockResolvedValueOnce({ grant: grantFor("plan-b", "nonce-2") });
    api.apply.mockReset().mockResolvedValue(resultFor("plan-b"));

    renderPanel();
    await createPlan();
    fireEvent.click(screen.getByRole("button", { name: "批准当前 digest" }));
    await screen.findByText("已取得当前精确计划的一次性 grant。");

    fireEvent.change(screen.getByLabelText("Release 版本"), {
      target: { value: "2.0.0" },
    });
    fireEvent.change(screen.getByLabelText("Release digest"), {
      target: { value: "release-b" },
    });
    expect(screen.queryByText("plan-a", { selector: "code" })).toBeNull();
    expect(
      screen.queryByRole("button", { name: "显式执行精确计划" }),
    ).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "生成只读计划" }));
    await screen.findByText("plan-b", { selector: "code" });
    expect(
      screen.getByRole("button", { name: "显式执行精确计划" }),
    ).toBeDisabled();
    expect(api.apply).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "批准当前 digest" }));
    await screen.findByText("已取得当前精确计划的一次性 grant。");
    expect(api.approve).toHaveBeenLastCalledWith({ plan_digest: "plan-b" });
    fireEvent.click(screen.getByRole("button", { name: "显式执行精确计划" }));
    await screen.findByText("applied");
    expect(api.apply).toHaveBeenCalledWith({
      plan_digest: "plan-b",
      grant: grantFor("plan-b", "nonce-2"),
    });
  });

  it("uses project_apply without a profile or targets and still applies through platform_apply", async () => {
    const projectPlan = {
      ...basePlan,
      plan_digest: "plan-project",
      targets: [],
      target_refs: [],
      steps: [
        {
          ...basePlan.steps[0],
          operation: "project.apply",
          target: paths.project,
        },
      ],
    };
    api.plan.mockReset().mockResolvedValue(projectPlan);
    api.approve
      .mockReset()
      .mockResolvedValue({ grant: grantFor("plan-project") });
    api.apply.mockReset().mockResolvedValue(resultFor("plan-project"));

    renderPanel();
    fireEvent.change(screen.getByLabelText("操作"), {
      target: { value: "project_apply" },
    });
    await selectLocalArtifacts(false);
    expect(screen.queryByLabelText("Profile ID")).toBeNull();
    expect(api.openProfileDialog).not.toHaveBeenCalled();
    expect(screen.getByRole("checkbox", { name: "Claude" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "生成只读计划" }));
    await screen.findByText("plan-project", { selector: "code" });
    expect(api.plan).toHaveBeenCalledWith({
      release: refs.release,
      governance: refs.governance,
      project: refs.project,
      profile: null,
      targets: [],
      action: "project_apply",
    });

    fireEvent.click(screen.getByRole("button", { name: "批准当前 digest" }));
    await screen.findByText("已取得当前精确计划的一次性 grant。");
    fireEvent.click(screen.getByRole("button", { name: "显式执行精确计划" }));
    await screen.findByText("applied");
    expect(api.apply).toHaveBeenCalledWith({
      plan_digest: "plan-project",
      grant: grantFor("plan-project"),
    });
    expect(api.recover).not.toHaveBeenCalled();
  });

  it("exports the ledger through Core with explicit frozen catalog, output and one-shot approval", async () => {
    api.openProfileDialog.mockResolvedValueOnce(paths.catalog);
    renderPanel();
    await screen.findByText("包内容一致");

    const exportButton = screen.getByRole("button", { name: "导出 profile" });
    expect(exportButton).toBeDisabled();
    fireEvent.click(
      screen.getByRole("button", { name: "添加 frozen catalog JSON" }),
    );
    await screen.findByText(paths.catalog, { selector: "code" });
    expect(api.openProfileDialog).toHaveBeenCalledWith("Frozen Catalog (JSON)");
    fireEvent.click(
      screen.getByRole("button", { name: "选择 profile 输出路径" }),
    );
    await screen.findByText(paths.exportOutput, { selector: "code" });
    expect(api.saveProfileDialog).toHaveBeenCalledWith();
    expect(dialogs.sqlFile).not.toHaveBeenCalled();
    expect(exportButton).toBeDisabled();

    const approval = screen.getByRole("checkbox", {
      name: "我批准将此 profile 写入所选输出路径。",
    });
    fireEvent.click(approval);
    fireEvent.click(exportButton);
    await screen.findByText("exported-profile-digest", { selector: "code" });
    expect(api.exportProfile).toHaveBeenCalledWith({
      output: paths.exportOutput,
      frozen_catalogs: [paths.catalog],
      approved: true,
    });
    expect(approval).not.toBeChecked();
    expect(api.plan).not.toHaveBeenCalled();
    expect(api.apply).not.toHaveBeenCalled();
  });

  it("surfaces export failure without a result or an implicit retry", async () => {
    api.exportProfile
      .mockReset()
      .mockRejectedValueOnce(new Error("missing_source: demo"));
    renderPanel();
    await screen.findByText("包内容一致");
    fireEvent.click(
      screen.getByRole("button", { name: "选择 profile 输出路径" }),
    );
    await screen.findByText(paths.exportOutput, { selector: "code" });
    const approval = screen.getByRole("checkbox", {
      name: "我批准将此 profile 写入所选输出路径。",
    });
    fireEvent.click(approval);
    fireEvent.click(screen.getByRole("button", { name: "导出 profile" }));

    await screen.findByText("missing_source: demo");
    expect(api.exportProfile).toHaveBeenCalledTimes(1);
    expect(api.exportProfile).toHaveBeenCalledWith({
      output: paths.exportOutput,
      frozen_catalogs: [],
      approved: true,
    });
    expect(screen.queryByText("Portable profile 已导出")).toBeNull();
    expect(approval).not.toBeChecked();
    expect(api.plan).not.toHaveBeenCalled();
    expect(api.apply).not.toHaveBeenCalled();
  });

  it("surfaces backend plan conflict errors without showing approval controls", async () => {
    api.plan
      .mockReset()
      .mockRejectedValue(new Error("同名外来文件，拒绝覆盖"));
    renderPanel();
    await selectLocalArtifacts();
    fireEvent.click(screen.getByRole("checkbox", { name: "Claude" }));
    fireEvent.click(screen.getByRole("button", { name: "生成只读计划" }));

    expect(await screen.findByText(/同名外来文件/)).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "批准当前 digest" }),
    ).toBeNull();
    expect(
      screen.queryByRole("button", { name: "显式执行精确计划" }),
    ).toBeNull();
    expect(api.approve).not.toHaveBeenCalled();
    expect(api.apply).not.toHaveBeenCalled();
  });

  it("invalidates failed grants without an implicit retry", async () => {
    api.approve
      .mockReset()
      .mockResolvedValueOnce({ grant: grantFor("plan-a", "expired") })
      .mockResolvedValueOnce({ grant: grantFor("plan-a", "replayed") });
    api.apply
      .mockReset()
      .mockRejectedValueOnce(new Error("grant expired"))
      .mockRejectedValueOnce(new Error("grant replayed"));

    renderPanel();
    await createPlan();
    for (const message of ["grant expired", "grant replayed"]) {
      fireEvent.click(screen.getByRole("button", { name: "批准当前 digest" }));
      await screen.findByText("已取得当前精确计划的一次性 grant。");
      fireEvent.click(screen.getByRole("button", { name: "显式执行精确计划" }));
      await screen.findByText(message);
      expect(
        screen.getByRole("button", { name: "显式执行精确计划" }),
      ).toBeDisabled();
    }
    expect(api.apply).toHaveBeenCalledTimes(2);
    expect(api.approve).toHaveBeenCalledTimes(2);
  });

  it("previews pending recovery and executes only with a new direction-bound grant", async () => {
    const pendingDoctor: PlatformDoctor = {
      ...baseDoctor,
      pending_operation: {
        operation_id: "operation-interrupted",
        plan_digest: "plan-interrupted",
        action: "profile.restore",
        stage: "staged",
        summary: "Process exited before commit",
      },
    };
    const recoveryPlan: PlatformPlan = {
      ...basePlan,
      action: "recover",
      plan_digest: "plan-recovery",
      recovery: {
        operation_id: "operation-interrupted",
        direction: "rollforward",
      },
    };
    const recoveryGrant = {
      ...grantFor("plan-recovery", "recovery-nonce"),
      action: "recover",
    };
    const recoveryResult: PlatformOperationResult = {
      ...resultFor("plan-recovery"),
      status: "recovered",
      operation_id: "operation-interrupted",
    };
    api.doctor.mockReset().mockResolvedValue(pendingDoctor);
    api.recover
      .mockResolvedValueOnce(recoveryPlan as never)
      .mockResolvedValueOnce(recoveryResult as never);
    api.approve.mockReset().mockResolvedValue({ grant: recoveryGrant });

    renderPanel();
    await screen.findByText("operation-interrupted");
    fireEvent.change(screen.getByLabelText("恢复方向"), {
      target: { value: "rollforward" },
    });
    expect(api.recover).not.toHaveBeenCalled();
    fireEvent.click(
      screen.getByRole("button", { name: "预览恢复计划（只读）" }),
    );
    await screen.findByText("plan-recovery", { selector: "code" });
    expect(api.recover).toHaveBeenNthCalledWith(1, {
      operation_id: "operation-interrupted",
      direction: "rollforward",
    });
    expect(api.apply).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "执行恢复" })).toBeDisabled();

    fireEvent.click(screen.getByRole("button", { name: "批准当前 digest" }));
    await screen.findByText("已取得当前精确计划的一次性 grant。");
    fireEvent.click(screen.getByRole("button", { name: "执行恢复" }));
    await screen.findByText("recovered");
    expect(api.recover).toHaveBeenNthCalledWith(2, {
      operation_id: "operation-interrupted",
      direction: "rollforward",
      plan_digest: "plan-recovery",
      grant: recoveryGrant,
    });
    expect(api.apply).not.toHaveBeenCalled();
  });

  it("surfaces doctor failures without issuing a write", async () => {
    api.doctor.mockReset().mockRejectedValue(new Error("doctor unavailable"));
    renderPanel();

    await screen.findByText("doctor unavailable");
    await waitFor(() => expect(api.doctor).toHaveBeenCalledTimes(1));
    expect(api.plan).not.toHaveBeenCalled();
    expect(api.approve).not.toHaveBeenCalled();
    expect(api.apply).not.toHaveBeenCalled();
    expect(api.recover).not.toHaveBeenCalled();
  });
});
