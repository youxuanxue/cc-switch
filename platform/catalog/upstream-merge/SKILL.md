---
name: upstream-merge
description: >-
  Standardized workflow for importing upstream changes into a fork repository.
  Use when reviewing upstream drift, preparing a merge/upstream-* branch or PR,
  resolving merge-tree conflicts, or preserving fork-specific invariants and commit shapes.
---

# Upstream Merge SOP

通用的 Fork 仓库上游对齐工作流。默认将 `upstream/main` 合入 `origin/main`；远端名与主分支名以宿主项目为准。需要 Node.js 22+ 和支持 `git merge-tree --write-tree` 的 Git 2.38+。

## 0. 流程心智与硬纪律

1. **保留公共历史**：
   Fork 仓库主线拥有独立演进的历史（PR 关联、Commit SHA、署名）。必须使用**非快进合并（`git merge --no-ff`）**保留已合并的提交链条。
2. **合并由人/Agent 手动主导，禁止 CI 无人值守自动合入**：
   Upstream merge 涉及业务不变量判断，严禁在 CI 中进行未经复核的自动 merge 或向生产自动发版。
3. **隔离分支验证**：
   必须在 `merge/upstream-YYYY-MM-DD` 分支上完成全部解冲突、编译与回归验证后，再向主仓库提 PR。创建或切换工作区使用 `git-worktree-submodule` skill，按其 `session_switch` 绑定 workdir 并运行 `session-check`；不要直接在当前 checkout 切分支。

## 1. 准备与机械证据

从本次加载的 `SKILL.md` 位置解析 [scripts/audit.mjs](scripts/audit.mjs) 的绝对路径，设为 `UPSTREAM_AUDIT`。脚本以当前 cwd 为被审仓库；不要为了执行它切到 skill 安装目录，也不要假设宿主仓库包含 `upstream-merge/scripts/`。

在宿主仓库 fetch 后固定本轮两端 SHA，后续审计和实际合并使用同一组 SHA：

```bash
git fetch origin main
git fetch upstream main

FORK_BASE=$(git rev-parse --verify origin/main^{commit})
UPSTREAM_TARGET=$(git rev-parse --verify upstream/main^{commit})
node "$UPSTREAM_AUDIT" --base "$FORK_BASE" --upstream "$UPSTREAM_TARGET" --head HEAD
```

默认引用为 `origin/main`、`upstream/main`、`HEAD`，也可用 `UPSTREAM_MERGE_BASE`、`UPSTREAM_MERGE_UPSTREAM`、`UPSTREAM_MERGE_HEAD` 设置；CLI 参数优先。审计不改 HEAD、index 或工作文件；`merge-tree --write-tree` 会写入 Git 对象库。

`audit.mjs` 输出结构化 JSON：
- `mergeBase`：共同祖先 Commit SHA。
- `upstreamCommitCount`：上游新增待合入提交数。
- `forkCommitCount`：Fork 仓库独有提交数。
- `dryRun.conflicts`：对固定的 base 与 upstream 预演三方合并；`true` 表示存在冲突，详情在 `dryRun.output`。无文本冲突仍需验证项目语义。
- `deletedForkFiles`：共同祖先到固定 fork base 之间删除的路径，不包含上游新增但尚未合入的文件；供冲突裁决参考，不能直接批量删除。
- `changes`：固定 fork base 到 head 的全部文件状态差异（关闭 rename 推断，迁移会显示删除与新增）。
- `forkFilesChanged`：本轮变化中，fork 在共同祖先之后改过的文件；用于发现无文本冲突的语义回退。
- `validationChanges`：本轮测试、preflight、检查脚本和 CI 配置的变化候选。按路径发现，不解析断言；非常规路径及内嵌测试需结合前两项核对。
- `commits`：`base..head` 的 short SHA + subject，合并后包含引入的上游提交和本地修复提交。

有冲突仍退出 0，表示审计成功，调用方必须读取 `dryRun.conflicts`；参数错误、无共同祖先或 Git 运行失败退出非零，停止后续合并。保存合并前的输出作为审计基线，合并后用同一组 SHA 与新的 HEAD 再运行。

### 行为保留基线

合并前读取宿主特性契约、owner 和测试；以固定 `$FORK_BASE` 的已交付行为为基线，不能用合并后的实现反推“需要保留什么”。没有契约时，从 fork 独有提交及对应测试提炼受影响的用户路径，记录在本轮审计或 PR 中，不默认新建完整文档体系。对受影响路径先运行原有验证；已有失败、无法运行或缺覆盖须明确记录，不能当作合并后删除验收的理由。

## 2. Commit 形状（三类提交）

为保障 PR 历史清晰可追溯，本轮新增的本地提交按职责划分为三类，B/C 按需产生；引入的上游原有提交保持不变。

### A. Merge Harness Commit
用 `git-worktree-submodule` 从 `$FORK_BASE` 创建隔离分支并完成会话绑定后，在返回的 workdir 执行（切换工具会话后仍使用上一步记录的固定 SHA）：

```bash
git merge --no-ff --no-commit "$UPSTREAM_TARGET"
```

冲突退出时先完成裁决与 stage，再按宿主项目的提交门禁生成 merge commit；其两个 parent 应保留 fork base 与本轮 upstream target。若目标已是 fork base 的祖先，则本轮无待合入内容，不制造空 merge。
- **职责**：
  - 纯粹完成三方合并并解决 Git 冲突。
  - 清理已被 Fork 新架构替代的废弃旧文件（`git rm`）。
  - 保障基础编译通过（构建不报错）。
- **红线**：绝不借机夹带无关功能，不私自删除上游正常逻辑。

### B. Invariant Commit（核心不变量修复）
- **职责**：
  - 修复因合并被上游意外冲刷的项目专属不变量（品牌、SSOT、定制端点、安全门禁）。
  - 读取宿主项目已声明的不变量及其机械守卫，不在通用 skill 中复制项目细节。

### C. Convergence / Refactor Commit（分叉收敛）
- **职责**：若上游对热点文件做了大幅重构导致冲突面激增，在合并后抽取为 facade / companion，收敛分叉面，降低下一次对齐成本。

## 3. 通用冲突裁决原则

1. **废弃与重构文件（modify/delete 冲突）**：
   - 若某文件在 Fork 仓库中已被彻底重构并删除，而上游在此文件上做了微小修补，**坚决保持删除（git rm）**。
   - 评估上游的修补意图（如 a11y 标签、错误处理），若必要则迁移至 Fork 的新组件/模块中。
2. **多语言与配置文件（locales / presets）**：
   - 采取并集策略：保留上游新增的 key，同时完整保留 Fork 专有的词条与配置。
3. **入口与路由定义**：
   - 保证 Fork 的架构特性（控制面、定制中间件、单例门禁）依然挂载，同时吸纳上游新增的路由或功能入口。
   - 文件、词条、后端接口仍在不代表功能仍在；验证从用户入口到实际结果的完整路径。
4. **测试与门禁变更**：
   - 根据 `forkFilesChanged`、`validationChanges` 检查固定 base 到 head 的 diff，包括文件内删除的用例、削弱的断言、skip/only、预期失败和 CI 过滤变化。不能整份接受上游测试来覆盖 fork 验收。
   - 为被移除的行为断言给出原行为 → 新验证及运行结果的对应关系；允许迁移定位器、文件和框架，不以“适配上游 UI”解释行为消失。未获用户明确授权退役的功能必须恢复。
   - 按宿主既有 runner/contract 机制确保关键验收被实际收集且通过；必测路径被删除、跳过或过滤也应失败。无需把各项目的用例 ID 或业务清单复制进本技能。

## 4. 宿主项目接入契约

读取项目已有的 `AGENTS.md` / `CLAUDE.md`、sentinel / contract 检查与专属 merge skill。项目有较多专属约束时，可在 `.cursor/skills/<project>-upstream-merge/SKILL.md` 集中声明并引用现有 owner：
1. **项目核心不变量（Invariants）**：如业务架构控制面、会话活体 SSOT、定制接口等。
2. **质量门禁矩阵（Validation）**：该项目的前后端构建、单元测试、类型检查与 Lint 命令。
3. **冲突裁决**：哪些已删除模块由哪些新 owner 承接，哪些配置不能简单取并集。

合并后的完整分支必须运行宿主 `scripts/preflight.sh`，并补跑该入口未覆盖的项目构建、测试与 lint；无此入口时使用项目声明的等价门禁。门禁失败进入修复闭环，不能提交或推送失败状态。只有存在 UI 工件时才按项目规则运行真实 UI e2e。

preflight 全绿不能抵消行为基线缺口。完成前核对上述断言迁移证据，并审查本轮对契约、必测清单和检查器本身的修改；审计报告只是变化线索，不是功能保留证明。报告仅比较提交，工作区未提交改动须另查 `git diff <head>`，不能将它声称为已审计的新 head。

```bash
PREFLIGHT_BASE="$FORK_BASE" bash scripts/preflight.sh
node "$UPSTREAM_AUDIT" --base "$FORK_BASE" --upstream "$UPSTREAM_TARGET" --head HEAD
```

## 5. PR Body 模板

```markdown
## 摘要
- 将 <upstream ref>@<upstream SHA> 合入 <fork>，保留上游历史。
- 上游新增 <upstreamCommitCount> 个提交；共同祖先 <mergeBase>，fork 独有 <forkCommitCount> 个提交。

## 风险
- <风险等级、冲突文件及裁决理由、不变量守卫结果>

## 验证
- <实际执行的命令、结果和未覆盖项；未执行的检查不能标记通过>

## 提交
<当前 PR base..HEAD 的完整 short SHA + subject 列表>
最新提交：<HEAD short SHA>
```

遵循 `product-dev.mdc` 的 PR 更新纪律；审计 `commits` 可用于 base 未变化的 PR。若 PR base 已推进，重新从当前 PR base 生成提交集合，不混淆本轮固定审计基线与当前 PR 比较基线。

经复审和 CI 全绿后等待用户本次合并授权。最终 PR 必须以保留 merge ancestry 的方式合入，不能 squash 或 rebase merge，否则下一轮仍会把同一批上游提交视为未合入。合并后验证本轮 upstream target 是目标主线的祖先（`git merge-base --is-ancestor`），并继续跟踪主线 CI。

## 6. Red Flags

1. 严禁 `git rebase upstream/main` 重写公共历史。
2. 严禁 `push -f` 到主分支。
3. 严禁复活已被重构删除的旧架构代码。
4. 严禁使用 `--no-verify` 跳过本地 preflight 门禁。
