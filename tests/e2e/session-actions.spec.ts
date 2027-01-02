import { expect, test } from "@playwright/test";
import { getRecordedInvokes, installTauriIpcHarness } from "./tauriIpcHarness";

const TWO_HOURS_MS = 2 * 60 * 60 * 1000;

const cleanupSessions = ["Idle", "Live"].map((title) => ({
  providerId: "codex",
  sessionId: title,
  title,
  projectDir: "/work/acme/app",
  sourcePath: `/tmp/${title}.jsonl`,
  lastActiveAt: Date.now() - TWO_HOURS_MS,
}));

test("cleanup scopes the whole batch to the selected Git repository", async ({
  page,
}) => {
  const repoPath = "/work/sub2api";
  const worktrees = {
    removable: ["-wt-a", "-task-21", "-main-a"].map((suffix) => ({
      path: repoPath + suffix,
      repoPath,
      head: "abc",
      branch: `chore/${suffix}`,
    })),
    skipped: [
      {
        path: "/work/other-wt-a",
        repoPath: "/work/other",
        skipReason: "dirty",
      },
    ],
  };
  await installTauriIpcHarness(page, {
    lastApp: "codex",
    sessions: [{ ...cleanupSessions[0], projectDir: "/work/sub2api-task-21" }],
    worktrees,
  });
  await page.goto("/");
  await page.getByRole("button", { name: "清理", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("combobox")).toHaveValue(repoPath);
  await expect(dialog).toContainText("已合并的工作目录 3");
  await expect(dialog).not.toContainText("有本地改动");
  const dirCheckbox = dialog.getByRole("checkbox", {
    name: /已合并的工作目录/,
  });
  await expect(dirCheckbox).not.toBeChecked();
  await dirCheckbox.check();
  await expect(
    dialog.getByText("/work/sub2api-wt-a · chore/-wt-a"),
  ).toBeVisible();
  await dialog.getByRole("button", { name: "确认清理" }).click();
  await expect(dialog).toContainText("3 个工作目录、3 个本地分支");
  const calls = await getRecordedInvokes(page);
  const batches = calls.filter(
    (c) => c.command === "remove_stale_registered_wts_worktrees",
  );
  expect(batches).toHaveLength(1);
  expect(batches[0].payload.targets).toEqual(worktrees.removable);
  expect(calls.some((c) => c.command === "prune_session_storage")).toBe(false);
});

test("cleanup requires an explicit scope when multiple repositories are visible", async ({
  page,
}) => {
  await installTauriIpcHarness(page, {
    sessions: [],
    worktrees: {
      skipped: [],
      removable: ["one", "two"].map((name) => ({
        path: `/work/${name}-wt-a`,
        repoPath: `/work/${name}`,
        head: "abc",
        branch: "chore/a",
      })),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "清理", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("combobox")).toHaveValue("?");
  await expect(dialog.getByRole("button", { name: "确认清理" })).toBeDisabled();
  await dialog.getByRole("combobox").selectOption("/work/two");
  const dirCheckbox = dialog.getByRole("checkbox", {
    name: /已合并的工作目录/,
  });
  await expect(dirCheckbox).not.toBeChecked();
  await expect(dialog.getByRole("button", { name: "确认清理" })).toBeDisabled();
  await dirCheckbox.check();
  await expect(dialog.getByText("/work/two-wt-a · chore/a")).toBeVisible();
  await dialog.getByRole("checkbox", { name: /对应的本地分支/ }).uncheck();
  await dialog.getByRole("button", { name: "确认清理" }).click();
  await expect(dialog).toContainText("1 个工作目录、0 个本地分支");
  const batch = (await getRecordedInvokes(page)).find(
    (c) => c.command === "remove_stale_registered_wts_worktrees",
  );
  expect(batch?.payload.targets).toEqual([
    {
      path: "/work/two-wt-a",
      repoPath: "/work/two",
      head: "abc",
      branch: "chore/a",
    },
  ]);
});

test("cleanup explains all retained worktrees when none can be removed", async ({
  page,
}) => {
  const repoPath = "/work/sub2api";
  const skipped = ["dirty", "dirty", "in_sidebar"].map((skipReason, index) => ({
    repoPath,
    path: repoPath + "-wt-" + index,
    skipReason,
  }));
  await installTauriIpcHarness(page, {
    sessions: [],
    worktrees: { removable: [], skipped },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "清理", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("combobox").selectOption(repoPath);
  await expect(dialog).toContainText("保留 3 个工作目录");
  await expect(dialog).toContainText("在 Codeg 侧栏打开 · 1");
  await dialog.getByText("有本地改动 · 2").click();
  await expect(dialog.getByText(skipped[0].path)).toBeVisible();
  await expect(dialog.getByText(skipped[1].path)).toBeVisible();
  await expect(dialog.getByRole("button", { name: "确认清理" })).toBeDisabled();
});

test("cleanup supports detached HEAD worktrees and explains recently active ones", async ({
  page,
}) => {
  const repoPath = "/work/sub2api";
  await installTauriIpcHarness(page, {
    sessions: [],
    worktrees: {
      removable: [
        {
          path: "/Users/me/.gemini/antigravity/worktrees/sub2api/detached-wt",
          repoPath,
          head: "deadbeef",
          branch: null,
        },
      ],
      skipped: [
        {
          path: "/Users/me/.gemini/antigravity/worktrees/sub2api/fresh-wt",
          repoPath,
          head: "cafebabe",
          branch: "feat/fresh",
          skipReason: "recent",
        },
      ],
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "清理", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("combobox").selectOption(repoPath);
  await expect(dialog).toContainText("近期新建或活动（24 小时内） · 1");

  const dirCheckbox = dialog.getByRole("checkbox", {
    name: /已合并的工作目录/,
  });
  await expect(dirCheckbox).not.toBeChecked();
  await dirCheckbox.check();

  const branchCheckbox = dialog.getByRole("checkbox", {
    name: /对应的本地分支/,
  });
  await expect(branchCheckbox).toBeDisabled();
  await expect(branchCheckbox).not.toBeChecked();
  await expect(dialog).toContainText("对应的本地分支 0");
  await expect(
    dialog.getByText(
      "~/.gemini/antigravity/worktrees/sub2api/detached-wt · 游离 HEAD（不删分支）",
    ),
  ).toBeVisible();

  await dialog.getByRole("button", { name: "确认清理" }).click();
  await expect(dialog).toContainText("1 个工作目录、0 个本地分支");
  const batch = (await getRecordedInvokes(page)).find(
    (c) => c.command === "remove_stale_registered_wts_worktrees",
  );
  expect(batch?.payload.deleteBranches).toBe(false);
  expect(batch?.payload.targets).toEqual([
    {
      path: "/Users/me/.gemini/antigravity/worktrees/sub2api/detached-wt",
      repoPath,
      head: "deadbeef",
      branch: null,
    },
  ]);
});

test(
  "Codex provider override reaches every resume action unchanged",
  { tag: "@fork-session-codex-resume-provider" },
  async ({ page, context }) => {
    const command = "codex resume old-thread -c 'model_provider=\"custom\"'";
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    await installTauriIpcHarness(page, {
      lastApp: "codex",
      expandedProjects: ["/work/acme/app"],
      sessions: [
        {
          providerId: "codex",
          sessionId: "old-thread",
          title: "Old TokenKey session",
          projectDir: "/work/acme/app",
          sourcePath: "/tmp/old-thread.jsonl",
          lastActiveAt: Date.now(),
          resumeCommand: command,
        },
      ],
    });
    await page.goto("/");
    const row = page.getByRole("button", {
      name: "Old TokenKey session",
      exact: true,
    });
    await row.hover();
    await page
      .getByRole("button", { name: /在 .* 中恢复 Old TokenKey session/ })
      .click();
    await expect
      .poll(async () =>
        (await getRecordedInvokes(page))
          .filter((call) => call.command === "launch_session_terminal")
          .map((call) => ({
            command: call.payload.command,
            cwd: call.payload.cwd,
          })),
      )
      .toEqual([{ command, cwd: "/work/acme/app" }]);
    await row.hover();
    await page
      .getByRole("button", {
        name: "复制「Old TokenKey session」的恢复命令",
        exact: true,
      })
      .click();
    await expect
      .poll(() => page.evaluate(() => navigator.clipboard.readText()))
      .toBe(command);

    await row.click();
    await page.getByRole("button", { name: "恢复会话", exact: true }).click();
    await expect
      .poll(async () =>
        (await getRecordedInvokes(page))
          .filter((call) => call.command === "launch_session_terminal")
          .map((call) => call.payload.command),
      )
      .toEqual([command, command]);
    await page
      .getByRole("button", { name: "更多恢复方式", exact: true })
      .click();
    await page.getByRole("menuitem", { name: /复制恢复命令/ }).click();
    await expect
      .poll(() => page.evaluate(() => navigator.clipboard.readText()))
      .toBe(command);
    await page.getByRole("button", { name: "站内终端", exact: true }).click();
    await expect
      .poll(async () =>
        (await getRecordedInvokes(page))
          .filter((call) => call.command === "spawn_session_pty")
          .map((call) => ({
            command: call.payload.command,
            cwd: call.payload.cwd,
            sessionId: call.payload.sessionId,
          })),
      )
      .toEqual([{ command, cwd: "/work/acme/app", sessionId: "old-thread" }]);
    await expect(page.getByText("运行中", { exact: true })).toBeVisible();
  },
);

test(
  "inactive cleanup excludes live sessions and waits for confirmation",
  { tag: "@fork-session-live-cleanup" },
  async ({ page }) => {
    await installTauriIpcHarness(page, {
      lastApp: "codex",
      sessions: [
        ...cleanupSessions,
        {
          providerId: "codex",
          sessionId: "JustEnded",
          title: "JustEnded",
          projectDir: "/work/acme/app",
          sourcePath: "/tmp/JustEnded.jsonl",
          lastActiveAt: Date.now(),
        },
        {
          providerId: "agy",
          sessionId: "native-only",
          title: "Antigravity transcript",
          projectDir: "/work/acme/app",
          sourcePath: "/tmp/native-only/transcript_full.jsonl",
        },
      ],
      liveSessionIds: ["Live"],
      expandedProjects: ["/work/acme/app"],
    });
    await page.goto("/");
    await page.getByRole("button", { name: /^应用：/ }).click();
    await page.getByRole("menuitemradio", { name: /^全部应用/ }).click();
    await page.getByRole("button", { name: "清理", exact: true }).click();
    const cleanup = page.getByRole("dialog", { name: "清理" });
    await cleanup.getByRole("tab", { name: "全部未活跃" }).click();
    await expect(cleanup).toContainText("保留 1 个活跃会话、1 个不可删会话");
    await expect(cleanup).toContainText("已保留 1 个最近 1 小时内活跃的会话");
    expect(
      (await getRecordedInvokes(page)).filter((call) =>
        call.command.startsWith("delete_session"),
      ),
    ).toEqual([]);
    await cleanup.getByRole("button", { name: "确认清理" }).click();
    await expect(cleanup).toContainText("已删除 1 个会话");
    await cleanup
      .getByRole("button", { name: "关闭", exact: true })
      .last()
      .click();
    const list = page.getByRole("region", { name: "会话列表" });
    await expect(
      list.getByRole("button", { name: "Idle", exact: true }),
    ).toHaveCount(0);
    await expect(
      list.getByRole("button", { name: "JustEnded", exact: true }),
    ).toBeVisible();
    await expect(
      list.getByRole("button", { name: "Live", exact: true }),
    ).toBeVisible();
    const deleted = (await getRecordedInvokes(page)).filter((call) =>
      call.command.startsWith("delete_session"),
    );
    expect(
      deleted.map((call) => ({
        command: call.command,
        sessionId: (call.payload.items as Array<{ sessionId: string }>).map(
          (item) => item.sessionId,
        ),
      })),
    ).toEqual([{ command: "delete_sessions", sessionId: ["Idle"] }]);
  },
);

test(
  "cleanup fails closed when live status is unavailable",
  { tag: "@fork-session-cleanup-probe-failure" },
  async ({ page }) => {
    await installTauriIpcHarness(page, {
      lastApp: "codex",
      sessions: cleanupSessions,
      liveProbeError: "Live status unavailable",
    });
    await page.goto("/");
    await page.getByRole("button", { name: "清理", exact: true }).click();
    const cleanup = page.getByRole("dialog", { name: "清理" });
    await cleanup.getByRole("tab", { name: "全部未活跃" }).click();
    await expect(cleanup).toContainText("Live status unavailable");
    await expect(
      cleanup.getByRole("button", { name: "确认清理" }),
    ).toBeDisabled();
    await cleanup.getByRole("button", { name: "取消", exact: true }).click();
    expect(
      (await getRecordedInvokes(page)).filter((call) =>
        call.command.startsWith("delete_session"),
      ),
    ).toEqual([]);
  },
);

test(
  "session actions are direct and project selection respects the current search",
  { tag: "@fork-session-actions" },
  async ({ page }, testInfo) => {
    await page.setViewportSize({ width: 900, height: 650 });
    await installTauriIpcHarness(page, {
      view: "sessions",
      lastApp: "codex",
      sessions: ["Alpha", "Beta"].map((title) => ({
        providerId: "codex",
        sessionId: title,
        title,
        projectDir: "/work/acme/app",
        sourcePath: `/tmp/${title}.jsonl`,
        lastActiveAt: Date.now(),
        resumeCommand: `codex resume ${title}`,
      })),
    });
    await page.goto("/");
    const refresh = page.getByRole("button", { name: "刷新列表", exact: true });
    await expect(refresh).toBeEnabled();
    const callsBefore = (await getRecordedInvokes(page)).filter(
      (call) => call.command === "list_sessions",
    ).length;
    await refresh.click();
    await expect
      .poll(
        async () =>
          (await getRecordedInvokes(page)).filter(
            (call) => call.command === "list_sessions",
          ).length,
      )
      .toBeGreaterThan(callsBefore);
    await expect(refresh).toBeEnabled();

    await page.getByRole("button", { name: "选择多个", exact: true }).click();
    const project = page.getByRole("checkbox", {
      name: "选择 app 项目分组内会话",
    });
    await project.check();
    await expect(
      page.getByText("已选 2 个会话", { exact: true }),
    ).toBeVisible();
    await project.uncheck();
    await expect(
      page.getByText("还没有选择会话", { exact: true }),
    ).toBeVisible();
    await page.getByRole("textbox", { name: "搜索会话" }).fill("Alpha");
    await project.check();
    await expect(
      page.getByText("已选 1 个会话", { exact: true }),
    ).toBeVisible();
    await page
      .getByRole("button", { name: "删除 1 个会话", exact: true })
      .click();
    const confirmation = page.getByRole("alertdialog");
    await expect(confirmation).toContainText("Alpha");
    await expect(confirmation).not.toContainText("Beta");
    await confirmation
      .getByRole("button", { name: "取消", exact: true })
      .click();
    expect(
      (await getRecordedInvokes(page)).filter((call) =>
        call.command.startsWith("delete_session"),
      ),
    ).toEqual([]);
    await page.getByRole("button", { name: "退出选择", exact: true }).click();

    await page.getByRole("textbox", { name: "搜索会话" }).fill("");
    await page.getByRole("button", { name: "新建会话", exact: true }).click();
    const create = page.getByRole("dialog", { name: "新建会话" });
    await create
      .getByRole("textbox", { name: "项目目录", exact: true })
      .fill("");
    await expect(
      create.getByRole("button", { name: "打开会话" }),
    ).toBeDisabled();
    await create
      .getByRole("textbox", { name: "项目目录", exact: true })
      .fill("/work/acme/app");
    await create.getByRole("button", { name: "打开会话" }).click();
    await expect
      .poll(async () =>
        (await getRecordedInvokes(page))
          .filter((call) => call.command === "launch_session_terminal")
          .map((call) => ({
            command: call.payload.command,
            cwd: call.payload.cwd,
          })),
      )
      .toEqual([{ command: "codex", cwd: "/work/acme/app" }]);
    await expect(create).not.toBeVisible();
    await page.screenshot({ path: testInfo.outputPath("sessions-900.png") });
  },
);

test(
  "empty sessions still allow storage cleanup without deleting anything",
  { tag: "@fork-session-empty-cleanup" },
  async ({ page }) => {
    await installTauriIpcHarness(page, { sessions: [] });
    await page.goto("/");
    await page.getByRole("button", { name: "清理", exact: true }).click();
    const cleanup = page.getByRole("dialog", { name: "清理" });
    await expect(
      cleanup.getByRole("checkbox", { name: "空目录和失效缓存" }),
    ).toBeEnabled();
    await expect(
      cleanup.getByRole("button", { name: "确认清理" }),
    ).toBeEnabled();
    await cleanup.getByRole("button", { name: "取消", exact: true }).click();
    expect(
      (await getRecordedInvokes(page)).filter((call) =>
        /delete_session|prune_session|launch_session/.test(call.command),
      ),
    ).toEqual([]);
  },
);

test(
  "cleanup deletes archived idle Antigravity Desktop sessions while protecting unarchived, live, and IDE ones",
  { tag: "@fork-session-agy-desktop-cleanup" },
  async ({ page }) => {
    const log = ".system_generated/logs/transcript_full.jsonl";
    await installTauriIpcHarness(page, {
      lastApp: "agy",
      expandedProjects: ["/work/acme/app"],
      liveSessionIds: ["desk-live"],
      sessions: [
        {
          providerId: "agy",
          sessionId: "desk-idle",
          title: "Desktop Archived Idle",
          projectDir: "/work/acme/app",
          sourcePath: `/Users/me/.gemini/antigravity/brain/desk-idle/${log}`,
          lastActiveAt: Date.now() - TWO_HOURS_MS,
          archived: true,
        },
        {
          providerId: "agy",
          sessionId: "desk-unarchived",
          title: "Desktop Sidebar Active",
          projectDir: "/work/acme/app",
          sourcePath: `/Users/me/.gemini/antigravity/brain/desk-unarchived/${log}`,
          lastActiveAt: Date.now() - TWO_HOURS_MS,
          archived: false,
        },
        {
          providerId: "agy",
          sessionId: "desk-live",
          title: "Desktop Archived Live",
          projectDir: "/work/acme/app",
          sourcePath: `/Users/me/.gemini/antigravity/brain/desk-live/${log}`,
          lastActiveAt: Date.now() - TWO_HOURS_MS,
          archived: true,
        },
        {
          providerId: "agy",
          sessionId: "ide-only",
          title: "IDE Native",
          projectDir: "/work/acme/app",
          sourcePath: `/Users/me/.gemini/antigravity-ide/brain/ide-only/${log}`,
          lastActiveAt: Date.now() - TWO_HOURS_MS,
          archived: true,
        },
      ],
    });
    await page.goto("/");
    await page.getByRole("button", { name: "清理", exact: true }).click();
    const cleanup = page.getByRole("dialog", { name: "清理" });
    await cleanup.getByRole("tab", { name: "全部未活跃" }).click();
    await expect(cleanup).toContainText("保留 1 个活跃会话、2 个不可删会话");
    await cleanup.getByRole("button", { name: "确认清理" }).click();
    await expect(cleanup).toContainText("已删除 1 个会话");
    const deleted = (await getRecordedInvokes(page)).filter((call) =>
      call.command.startsWith("delete_session"),
    );
    expect(
      deleted.map((call) => ({
        command: call.command,
        sessionId: (call.payload.items as Array<{ sessionId: string }>).map(
          (item) => item.sessionId,
        ),
      })),
    ).toEqual([{ command: "delete_sessions", sessionId: ["desk-idle"] }]);
  },
);

test(
  "cleanup deletes archived WorkBuddy and idle CodeBuddy sessions plus managed tool worktrees while protecting unarchived and live ones",
  { tag: "@fork-session-buddy-cleanup" },
  async ({ page }) => {
    await installTauriIpcHarness(page, {
      lastApp: "all",
      expandedProjects: ["/work/acme/app"],
      liveSessionIds: ["cb-live"],
      sessions: [
        {
          providerId: "workbuddy",
          sessionId: "wb-arch",
          title: "WorkBuddy Archived",
          projectDir: "/work/acme/app",
          sourcePath:
            "/Users/me/.workbuddy/projects/work-acme-app/wb-arch.jsonl",
          lastActiveAt: Date.now() - TWO_HOURS_MS,
          archived: true,
        },
        {
          providerId: "workbuddy",
          sessionId: "wb-open",
          title: "WorkBuddy Unarchived",
          projectDir: "/work/acme/app",
          sourcePath:
            "/Users/me/.workbuddy/projects/work-acme-app/wb-open.jsonl",
          lastActiveAt: Date.now() - TWO_HOURS_MS,
          archived: false,
        },
        {
          providerId: "codebuddy",
          sessionId: "cb-idle",
          title: "CodeBuddy Idle",
          projectDir: "/work/acme/app/.codebuddy/worktrees/cb-task",
          sourcePath:
            "/Users/me/.codebuddy/projects/work-acme-app/cb-idle.jsonl",
          lastActiveAt: Date.now() - TWO_HOURS_MS,
        },
        {
          providerId: "codebuddy",
          sessionId: "cb-live",
          title: "CodeBuddy Live",
          projectDir: "/work/acme/app",
          sourcePath:
            "/Users/me/.codebuddy/projects/work-acme-app/cb-live.jsonl",
          lastActiveAt: Date.now() - TWO_HOURS_MS,
        },
      ],
      worktrees: {
        removable: [
          {
            head: "1111111",
            path: "/Users/me/.gemini/antigravity/worktrees/app/agy-done",
            repoPath: "/work/acme/app",
            branch: "feat/agy-done",
          },
          {
            head: "2222222",
            path: "/Users/me/WorkBuddy/Worktrees/app/wb-done",
            repoPath: "/work/acme/app",
            branch: "feat/wb-done",
          },
          {
            head: "3333333",
            path: "/work/acme/app/.codebuddy/worktrees/cb-task",
            repoPath: "/work/acme/app",
            branch: "feat/cb-task",
          },
        ],
        skipped: [],
      },
    });
    await page.goto("/");
    await page.getByRole("button", { name: "清理", exact: true }).click();
    const cleanup = page.getByRole("dialog", { name: "清理" });
    await cleanup.getByRole("tab", { name: "全部未活跃" }).click();
    await expect(cleanup).toContainText("保留 1 个活跃会话、1 个不可删会话");
    await expect(cleanup).toContainText("已合并的工作目录 3");
    const dirCheckbox = cleanup.getByRole("checkbox", {
      name: /已合并的工作目录/,
    });
    await expect(dirCheckbox).not.toBeChecked();
    await dirCheckbox.check();
    await expect(
      cleanup.getByText(
        "~/.gemini/antigravity/worktrees/app/agy-done · feat/agy-done",
      ),
    ).toBeVisible();
    await cleanup.getByRole("button", { name: "确认清理" }).click();
    await expect(cleanup).toContainText("已删除 2 个会话、3 个工作目录");
    const invokes = await getRecordedInvokes(page);
    const deleted = invokes.filter((call) =>
      call.command.startsWith("delete_session"),
    );
    expect(
      deleted.map((call) => ({
        command: call.command,
        sessionIds: (call.payload.items as Array<{ sessionId: string }>).map(
          (item) => item.sessionId,
        ),
      })),
    ).toEqual([
      { command: "delete_sessions", sessionIds: ["wb-arch", "cb-idle"] },
    ]);
    const removedWts = invokes.filter(
      (call) => call.command === "remove_stale_registered_wts_worktrees",
    );
    expect(removedWts).toHaveLength(1);
    expect(
      (removedWts[0].payload.targets as Array<{ path: string }>).map(
        (t) => t.path,
      ),
    ).toEqual([
      "/Users/me/.gemini/antigravity/worktrees/app/agy-done",
      "/Users/me/WorkBuddy/Worktrees/app/wb-done",
      "/work/acme/app/.codebuddy/worktrees/cb-task",
    ]);
  },
);
