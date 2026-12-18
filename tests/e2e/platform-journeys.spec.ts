import { expect, test } from "@playwright/test";
import { getRecordedInvokes, installTauriIpcHarness } from "./tauriIpcHarness";

test(
  "Skills page filters installed tools, enables bundled skills, and syncs global CLAUDE.md",
  { tag: "@fork-platform-cutover" },
  async ({ page }) => {
    await installTauriIpcHarness(page, {});
    await page.goto("/");
    await page.getByRole("button", { name: "Skills", exact: true }).click();

    await expect(
      page.getByRole("heading", { name: "Skills 管理", exact: true }),
    ).toBeVisible();
    await expect(page.getByText(/本机已安装的 AI 工具/)).toBeVisible();
    const toolsGroup = page.getByRole("group", { name: "在用 AI 工具" });
    await expect(
      toolsGroup.getByText("Claude Code", { exact: true }),
    ).toBeVisible();
    await expect(toolsGroup.getByText("Cursor", { exact: true })).toBeVisible();
    await expect(toolsGroup.getByText("OpenCode", { exact: true })).toHaveCount(
      0,
    );

    // Sync global ~/.claude/CLAUDE.md
    await page.getByRole("button", { name: "立即同步", exact: true }).click();
    await expect(
      page.getByRole("button", { name: "立即同步", exact: true }),
    ).toHaveCount(0);

    // Enable bundled skills
    await page.getByRole("button", { name: /一键启用全部内置/ }).click();
    await expect(page.getByText("xj-review", { exact: true })).toBeVisible();

    const commands = (await getRecordedInvokes(page)).map((i) => i.command);
    expect(commands).toContain("platform_sync_global_claude_md");
    expect(commands).toContain("platform_install_bundled_skills");
  },
);

test(
  "Projects Governance page adds local Git repos and applies bundled governance",
  { tag: ["@fork-platform-cutover", "@fork-platform-recovery"] },
  async ({ page }) => {
    await installTauriIpcHarness(page, {
      pickedDirectories: ["/work/demo-repo"],
    });
    await page.goto("/");
    await page.getByRole("button", { name: "项目治理", exact: true }).click();

    await expect(
      page.getByRole("heading", { name: "项目治理", exact: true }),
    ).toBeVisible();
    await page.getByRole("button", { name: "添加项目", exact: true }).click();

    await expect(page.getByText("/work/demo-repo")).toBeVisible();
    await expect(page.getByText("未接入", { exact: true })).toBeVisible();

    await page.getByRole("button", { name: "应用规则", exact: true }).click();
    await expect(page.getByText("已最新", { exact: true })).toBeVisible();

    const commands = (await getRecordedInvokes(page)).map((i) => i.command);
    expect(commands).toContain("platform_inspect_project");
    expect(commands).toContain("platform_apply_project");
  },
);
