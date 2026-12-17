import { expect, test, type Page } from "@playwright/test";
import type { PlatformDoctor, PlatformPlan } from "../../src/lib/api/platform";
import {
  getRecordedInvokes,
  installTauriIpcHarness,
  releaseDeferredInvoke,
} from "./tauriIpcHarness";

const paths = {
  release: "/offline/release",
  governance: "/offline/release/governance",
  project: "/work/project",
  profile: "/offline/profile.json",
  catalog: "/offline/frozen-catalog.json",
  exportOutput: "/offline/exported-profile.json",
};

const planA: PlatformPlan = {
  schema: 1,
  action: "profile.restore",
  plan_digest: "plan-a",
  device: "device-e2e",
  prestate_digest: "prestate-a",
  implementation_digest: "implementation-a",
  release: { version: "1.0.0", digest: "release-a", path: paths.release },
  governance: null,
  project: null,
  profile: {
    id: "profile-a",
    digest: "profile-digest-a",
    path: paths.profile,
  },
  targets: ["claude"],
  target_refs: [{ agent: "claude", path: "/home/e2e/.claude/skills" }],
  risk_level: "r3",
  risk_summary: "Only this exact device-local plan may execute.",
  steps: [
    {
      id: "restore-claude",
      operation: "profile.restore",
      target: "/home/e2e/.claude/skills",
      description: "Restore the approved portable profile.",
      risk: "r3",
    },
  ],
};

const planB: PlatformPlan = {
  ...planA,
  plan_digest: "plan-b",
  release: { ...planA.release, version: "2.0.0", digest: "release-b" },
};

const healthyDoctor: PlatformDoctor = {
  schema: 1,
  pending_operation: null,
  checks: [
    {
      id: "skills-integrity",
      status: "passed",
      summary: "Skills ledger and projections are aligned.",
    },
  ],
  writer_evidence: [],
  service: { pending_operations: [] },
};

async function openRealSkillsPage(page: Page) {
  await page.goto("/");
  await page.getByRole("button", { name: "Skills", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "生产接管", exact: true }),
  ).toBeVisible();
}

async function chooseLocalArtifacts(page: Page, includeProfile = true) {
  const dirPickers = includeProfile
    ? ([["选择 Release 目录", paths.release]] as const)
    : ([
        ["选择 Release 目录", paths.release],
        ["选择 Governance 目录", paths.governance],
        ["选择 Project 目录", paths.project],
      ] as const);
  for (const [button, path] of dirPickers) {
    await page.getByRole("button", { name: button, exact: true }).click();
    await expect(page.getByText(path, { exact: true })).toBeVisible();
  }
  if (includeProfile) {
    await page
      .getByRole("button", { name: "选择 profile 文件", exact: true })
      .click();
    await expect(page.getByText(paths.profile, { exact: true })).toBeVisible();
  }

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
        ["生成器契约", "platform-generator-v1"],
        ["旧 gitlink", "a".repeat(40)],
        ["Project ID", "project-a"],
      ] as const);
  for (const [label, value] of values) {
    await page.getByLabel(label, { exact: true }).fill(value);
  }
}

test(
  "selects local artifacts, reapproves a changed plan and applies only the current grant",
  { tag: "@fork-platform-cutover" },
  async ({ page }) => {
    await installTauriIpcHarness(page, {
      pickedDirectories: [paths.release, paths.governance, paths.project],
      pickedProfiles: [paths.profile],
      platform: { doctor: healthyDoctor, plans: [planA, planB] },
    });
    await openRealSkillsPage(page);
    await expect(
      page.getByRole("heading", { name: "Skills 管理", exact: true }),
    ).toBeVisible();
    await expect(
      page.getByRole("heading", { name: "在用 Agent", exact: true }),
    ).toBeVisible();

    await chooseLocalArtifacts(page);
    await page.getByRole("checkbox", { name: "Claude", exact: true }).check();
    await page
      .getByRole("button", { name: "生成只读计划", exact: true })
      .click();
    await expect(page.getByText("plan-a", { exact: true })).toBeVisible();
    await expect(
      page.getByText("/home/e2e/.claude/skills", { exact: true }).first(),
    ).toBeVisible();
    await page
      .getByRole("button", { name: "批准当前 digest", exact: true })
      .click();
    await expect(
      page.getByText("已取得当前精确计划的一次性 grant。", { exact: true }),
    ).toBeVisible();

    await page.getByLabel("Release 版本", { exact: true }).fill("2.0.0");
    await page.getByLabel("Release digest", { exact: true }).fill("release-b");
    await expect(page.getByText("plan-a", { exact: true })).toHaveCount(0);
    await page
      .getByRole("button", { name: "生成只读计划", exact: true })
      .click();
    await expect(page.getByText("plan-b", { exact: true })).toBeVisible();
    await expect(
      page.getByRole("button", { name: "显式执行精确计划", exact: true }),
    ).toBeDisabled();
    await page
      .getByRole("button", { name: "批准当前 digest", exact: true })
      .click();
    await page
      .getByRole("button", { name: "显式执行精确计划", exact: true })
      .click();
    await expect(page.getByText("applied", { exact: true })).toBeVisible();

    const calls = await getRecordedInvokes(page);
    const planCalls = calls.filter((call) => call.command === "platform_plan");
    expect(calls.some((call) => call.command === "open_file_dialog")).toBe(
      false,
    );
    expect(
      calls.filter((call) => call.command === "open_portable_profile_dialog"),
    ).toHaveLength(1);
    expect(planCalls).toHaveLength(2);
    expect(planCalls[0].payload).toEqual({
      request: {
        release: planA.release,
        governance: planA.governance,
        project: planA.project,
        profile: planA.profile,
        targets: ["claude"],
        action: "profile_restore",
      },
    });
    expect(planCalls[0].payload.request).not.toHaveProperty("target_paths");
    const approvals = calls.filter(
      (call) => call.command === "platform_approve",
    );
    expect(approvals.map((call) => call.payload.request)).toEqual([
      { plan_digest: "plan-a" },
      { plan_digest: "plan-b" },
    ]);
    const applies = calls.filter((call) => call.command === "platform_apply");
    expect(applies).toHaveLength(1);
    expect(applies[0].payload.request).toMatchObject({
      plan_digest: "plan-b",
      grant: { plan_digest: "plan-b" },
    });
  },
);

test("exports a ledger profile through Core with frozen catalog and explicit approval", async ({
  page,
}) => {
  await installTauriIpcHarness(page, {
    pickedProfiles: [paths.catalog],
    pickedProfileOutputs: [paths.exportOutput],
    platform: { doctor: healthyDoctor },
  });
  await openRealSkillsPage(page);
  await page
    .getByRole("button", { name: "添加 frozen catalog JSON", exact: true })
    .click();
  await expect(page.getByText(paths.catalog, { exact: true })).toBeVisible();
  await page
    .getByRole("button", { name: "选择 profile 输出路径", exact: true })
    .click();
  await expect(
    page.getByText(paths.exportOutput, { exact: true }),
  ).toBeVisible();
  const exportButton = page.getByRole("button", {
    name: "导出 profile",
    exact: true,
  });
  await expect(exportButton).toBeDisabled();
  await page
    .getByRole("checkbox", {
      name: "我批准将此 profile 写入所选输出路径。",
      exact: true,
    })
    .check();
  await exportButton.click();
  await expect(
    page.getByText("exported-e2e-digest", { exact: true }),
  ).toBeVisible();

  const calls = await getRecordedInvokes(page);
  expect(
    calls.find((call) => call.command === "platform_export")?.payload,
  ).toEqual({
    request: {
      output: paths.exportOutput,
      frozen_catalogs: [paths.catalog],
      approved: true,
    },
  });
  expect(
    calls.find((call) => call.command === "save_portable_profile_dialog")
      ?.payload,
  ).toEqual({ defaultName: "portable-profile.json" });
  expect(calls.some((call) => call.command === "open_file_dialog")).toBe(false);
  expect(calls.some((call) => call.command === "save_file_dialog")).toBe(false);
});

test("shows a Core export failure without writing through another API", async ({
  page,
}) => {
  await installTauriIpcHarness(page, {
    pickedProfileOutputs: [paths.exportOutput],
    platform: { doctor: healthyDoctor, exportError: "missing_source: demo" },
  });
  await openRealSkillsPage(page);
  await page
    .getByRole("button", { name: "选择 profile 输出路径", exact: true })
    .click();
  await page
    .getByRole("checkbox", {
      name: "我批准将此 profile 写入所选输出路径。",
      exact: true,
    })
    .check();
  await page.getByRole("button", { name: "导出 profile", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("missing_source: demo");
  await expect(page.getByText("Portable profile 已导出")).toHaveCount(0);

  const calls = await getRecordedInvokes(page);
  expect(
    calls.filter((call) => call.command === "platform_export"),
  ).toHaveLength(1);
  expect(calls.some((call) => call.command === "platform_apply")).toBe(false);
});

test("legacy and Platform writes mutually exclude each other in both orders", async ({
  page,
}) => {
  await installTauriIpcHarness(page, {
    pickedProfileOutputs: [paths.exportOutput],
    deferredCommands: ["skills_core_agents_remove", "platform_export"],
    platform: { doctor: healthyDoctor },
  });
  await openRealSkillsPage(page);
  await page
    .getByRole("button", { name: "选择 profile 输出路径", exact: true })
    .click();
  await page
    .getByRole("checkbox", {
      name: "我批准将此 profile 写入所选输出路径。",
      exact: true,
    })
    .check();
  const remove = page.getByRole("button", { name: "出门", exact: true });
  const exportButton = page.getByRole("button", {
    name: "导出 profile",
    exact: true,
  });

  await remove.click();
  await expect(exportButton).toBeDisabled();
  await expect
    .poll(async () =>
      (await getRecordedInvokes(page)).filter(
        (call) => call.command === "skills_core_agents_remove",
      ),
    )
    .toHaveLength(1);
  expect(
    (await getRecordedInvokes(page)).filter(
      (call) => call.command === "platform_export",
    ),
  ).toHaveLength(0);

  expect(await releaseDeferredInvoke(page, "skills_core_agents_remove")).toBe(
    1,
  );
  await expect(exportButton).toBeEnabled();
  await exportButton.click();
  await expect(remove).toBeDisabled();
  await expect
    .poll(async () =>
      (await getRecordedInvokes(page)).filter(
        (call) => call.command === "platform_export",
      ),
    )
    .toHaveLength(1);
  expect(
    (await getRecordedInvokes(page)).filter(
      (call) => call.command === "skills_core_agents_remove",
    ),
  ).toHaveLength(1);

  expect(await releaseDeferredInvoke(page, "platform_export")).toBe(1);
  await expect(
    page.getByText("exported-e2e-digest", { exact: true }),
  ).toBeVisible();
  await expect(remove).toBeEnabled();
});

test("project_apply requires no profile and sends no target override", async ({
  page,
}) => {
  const projectPlan: PlatformPlan = {
    ...planA,
    action: "project.apply",
    plan_digest: "plan-project",
    governance: {
      version: "3.0.0",
      digest: "governance-a",
      generator_contract: "platform-generator-v1",
      legacy_gitlink: "a".repeat(40),
      path: paths.governance,
    },
    project: {
      id: "project-a",
      path: paths.project,
    },
    profile: null,
    targets: [],
    target_refs: [],
    steps: [
      {
        ...planA.steps[0],
        operation: "project.apply",
        target: paths.project,
      },
    ],
  };
  await installTauriIpcHarness(page, {
    pickedDirectories: [paths.release, paths.governance, paths.project],
    platform: { doctor: healthyDoctor, plans: [projectPlan] },
  });
  await openRealSkillsPage(page);
  await page.getByLabel("操作", { exact: true }).selectOption("project_apply");
  await expect(
    page.getByRole("button", { name: "选择 profile 文件", exact: true }),
  ).toHaveCount(0);
  await chooseLocalArtifacts(page, false);
  await page.getByRole("button", { name: "生成只读计划", exact: true }).click();
  await expect(page.getByText("plan-project", { exact: true })).toBeVisible();
  await page
    .getByRole("button", { name: "批准当前 digest", exact: true })
    .click();
  await page
    .getByRole("button", { name: "显式执行精确计划", exact: true })
    .click();
  await expect(page.getByText("applied", { exact: true })).toBeVisible();

  const calls = await getRecordedInvokes(page);
  const planCall = calls.find((call) => call.command === "platform_plan");
  expect(planCall?.payload).toEqual({
    request: {
      release: projectPlan.release,
      governance: projectPlan.governance,
      project: projectPlan.project,
      profile: null,
      targets: [],
      action: "project_apply",
    },
  });
  expect(calls.some((call) => call.command === "open_file_dialog")).toBe(false);
  expect(
    calls.some((call) => call.command === "open_portable_profile_dialog"),
  ).toBe(false);
});

test(
  "recovers a pending operation after preview and a fresh grant even when legacy doctor fails",
  { tag: "@fork-platform-recovery" },
  async ({ page }) => {
    const pendingDoctor: PlatformDoctor = {
      ...healthyDoctor,
      pending_operation: {
        operation_id: "operation-interrupted",
        plan_digest: "plan-interrupted",
        action: "profile.restore",
        stage: "staged",
        summary: "Process exited before commit",
      },
    };
    const recoveryPlan: PlatformPlan = {
      ...planA,
      action: "recover",
      plan_digest: "plan-recovery",
      recovery: {
        operation_id: "operation-interrupted",
        direction: "rollforward",
      },
    };
    await installTauriIpcHarness(page, {
      skillsCoreDoctorError: "legacy doctor unavailable",
      platform: { doctor: pendingDoctor, recoveryPlan },
    });
    await openRealSkillsPage(page);
    await expect(page.getByRole("alert")).toContainText(
      "legacy doctor unavailable",
    );
    await expect(
      page.getByRole("button", { name: "重试", exact: true }),
    ).toBeVisible();
    await expect(
      page.getByText("operation-interrupted", { exact: true }),
    ).toBeVisible();

    await page
      .getByLabel("恢复方向", { exact: true })
      .selectOption("rollforward");
    await page
      .getByRole("button", { name: "预览恢复计划（只读）", exact: true })
      .click();
    await expect(
      page.getByText("plan-recovery", { exact: true }),
    ).toBeVisible();
    await expect(
      page.getByRole("button", { name: "执行恢复", exact: true }),
    ).toBeDisabled();
    await page
      .getByRole("button", { name: "批准当前 digest", exact: true })
      .click();
    await page.getByRole("button", { name: "执行恢复", exact: true }).click();
    await expect(page.getByText("recovered", { exact: true })).toBeVisible();
    await expect(
      page.getByText("无未完成 operation。", { exact: true }),
    ).toBeVisible();

    const calls = await getRecordedInvokes(page);
    const recoveries = calls.filter(
      (call) => call.command === "platform_recover",
    );
    expect(recoveries).toHaveLength(2);
    expect(recoveries[0].payload).toEqual({
      request: {
        operation_id: "operation-interrupted",
        direction: "rollforward",
      },
    });
    expect(recoveries[1].payload.request).toMatchObject({
      operation_id: "operation-interrupted",
      direction: "rollforward",
      plan_digest: "plan-recovery",
      grant: { plan_digest: "plan-recovery" },
    });
    expect(calls.some((call) => call.command === "platform_apply")).toBe(false);
  },
);
