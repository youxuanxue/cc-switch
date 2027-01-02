---
name: xj-review
description: >-
  Run xj-review code review to merge-ready state. Use for review/代码审查/PR review/diff review/merge-ready checks; aligns the branch onto latest origin/main via rebase first, runs mechanical gates, auto-fixes clear defects and pushes PR updates, and never merges without user authorization.
---

# xj-review — 代码审查

对当前 PR、分支 diff、commit 范围或指定文件做证据驱动的代码审查，直到 `merge-ready`。未指定范围时默认以 `origin/main` 为基线审查 `origin/main...HEAD`（PR 的目标分支非 `main` 时，以 PR 的 `baseRefName` 作为 `<base>`）。

## 0. 先对齐最新基线（默认 `origin/main`）

每次 `xj-review` 开始前，必须先刷新远端基线并检查分叉，禁止基于本地陈旧 `origin/<base>` 做审查：

1. **刷新远端引用**：执行 `git fetch origin <base>`（若当前分支已关联远端分支，一并刷新跟踪引用以便 `--force-with-lease` 使用最新基线）。`fetch` 失败时直接报错停止，不静默降级到旧基线。
2. **检查落后提交**：运行 `git rev-list --count HEAD..origin/<base>`；结果为 `0` 时已对齐，直接进入 §1。
3. **落后时按场景处理**：
   - **只读审查（read-only review）、指定 commit 范围/文件审查，或当前位于 `main`/`master`/detached `HEAD`**：不修改分支历史；用 `git merge-tree --write-tree origin/<base> HEAD` 检查冲突，把“落后 `origin/<base>` N 个提交 / 存在冲突”直接记为 `high` 阻塞项，不可宣告 `merge-ready`。
   - **保留合并祖先的分支（`merge/upstream-*` 或 `git rev-list --merges origin/<base>..HEAD` 非空）**：**严禁**用普通 `git rebase` 扁平化合并历史；改用 `git merge --no-edit origin/<base>` 保持 merge ancestry（或按 `upstream-merge` 规范处理）。
   - **常规未合并开发/PR 分支（默认路径）**：先确认工作区干净（有未提交改动时先妥善处理，不丢弃 WIP），执行 `git rebase origin/<base>`：
     - 无冲突或冲突纯机械且修法明确：解冲突并 `git rebase --continue`，进入 §1 重跑完整门禁与审查。
     - 冲突涉及业务/架构/公共契约取舍或意图不明：先 `git rebase --abort` 保持工作区干净，向人类说明冲突与选项后暂停等待决策。
     - rebase 改写了 commit SHA，若分支已推送，门禁通过后更新 PR 正文（`提交` 列表与最新 `HEAD` 短 SHA）并用 `git push --force-with-lease` 同步当前 PR 分支。

## 1. 机械门禁先行

1. 在完成 §0 基线对齐后，先跑项目门禁并把输出当 ground-truth：`PREFLIGHT_BASE=origin/<base> bash scripts/preflight.sh`（默认 `origin/main`）；无项目脚本时用 `.cc-switch/governance/templates/preflight.sh`。`FAIL` 直接作为高优先级 finding，`PASS` 的机械项不重复质疑。
   - **复用规则**：若当前干净 `HEAD` 在进入 `xj-review` 前刚刚通过了完整 `preflight` 且期间无 rebase 或任何代码改动，直接复用该次 `PASS` 结果；一旦发生 rebase 或修复改写了代码，必须重跑完整 `preflight`。
2. 审查对象是 PR 时，用本 skill 自带的 [scripts/ci_wait.py](scripts/ci_wait.py) 后台异步等待远程 CI，不盲目轮询（务必绑定对齐/修复后的最新 `HEAD_SHA`）：
   ```bash
   python3 <xj-review-skill-dir>/scripts/ci_wait.py <PR号> --repo <owner/repo> --expected-head "$(git rev-parse HEAD)" --timeout 1800 --json
   ```
   - 默认保持 `--timeout 1800 --json` 并采用后台异步等待；**严禁**用 `|| true` 吞掉退出码，也禁止把 `--timeout` 压低到 `120s` 以下再退回手动 `gh pr checks` 轮询。
   - `--expected-head` 支持完整 40 位或不少于 7 位的短 SHA（优先传 `$(git rev-parse HEAD)`）；当结果为 `failure` 时，直接检查输出 JSON 中的 `failed_details`（含 `detail`/`url`）。
   - 若仓库下不存在任何 `.github/workflows/*.yml` 且无外部检查，传 `--allow-no-checks` 直接获取 `base_ref`/`mergeable`/`merge_state`/`is_draft`，避免空等 `checks-not-registered` 超时。

## 2. 本项目额外关注

常规的正确性、错误处理、测试质量按你的判断审；只报阻塞问题、真实缺陷、安全隐患、缺失验证，不做风格吹毛求疵。额外核对：

- **全仓 SSOT 反搜**：PR 涉及公共契约、新旧路径替代或抽象通用化时，用 diff 中的核心概念/旧路径定向 `rg` 全仓，查文档与决策台账滞后、旧脚本/旧路径未退场、并行入口（CLI/Web/API/UI）能力分裂、全局 Prompt/默认配置残留。命中给 `high`，要求同 PR 收口。
- **隐私**：私有 IP、个人本机路径、内部邮箱、密钥不得进仓。
- **静默吞错**：逐个判断 `|| true`、空 catch 是否掩盖真实失败。
- **独立审查**：凡主代理自行实现的非平凡改动（多文件或含逻辑变更），至少跑 1 轮独立只读的 `xj-reviewer` 审计，不得由实现者自行签发 `merge-ready`。
- **`xj-reviewer` 派发效率**：派发时一并传入父代理已通过的 `preflight` 摘要，避免 `xj-reviewer` 重复跑 `preflight` 或全量测试；进入第 2 轮及以上复审时，传入上一轮 findings 与增量范围（`prev_sha..HEAD`），既核验修复是否到位，又对抗性排查修复引入的新边界问题，不重复通读未改动文件。
- diff 很大或跨多个子系统时，可按维度（正确性 / 安全 / SSOT / 测试）并行分给子代理审查后汇总。

## 3. Finding 与自动修复闭环

每条 finding：严重度（`critical`/`high`/`medium`/`low`）、`file:line`、问题与影响、建议修法。

- **清晰可修的缺陷（默认直接修，不打扰人类）**：凡阻塞项（`critical`/`high`）或确定无疑的真实缺陷，且修复方案清晰、不涉及业务/架构取舍或不可逆外部副作用，**禁止中途停下请示“是否修复 / 是否推送”**。在当前未合并分支内直接集中修复、补齐回归测试、重跑完整本地门禁（`preflight`）、提交、更新 PR 正文并推送到当前 PR 分支（rebase 改写历史后用 `git push --force-with-lease`，纯追加提交用常规 `git push`）；随后复审并等待新 `HEAD` 的远程 CI，自动闭环直到零阻塞（上限 3 轮）。
- **禁止降级逃避修复**：已确认的边界缺陷、回归问题或缺失的关键行为测试，必须在当前闭环内直接自动修复，不得降级写成“非阻塞建议”迫使用户再次手动触发 `/xj-review`。
- **仅在需要人工裁决时才暂停**：① 修复或 rebase 冲突涉及业务/产品/架构取舍、新增公共契约变更或意图不明确；② 触及不可逆外部副作用（生产部署、数据迁移、已 apply 的 DB schema 等）；③ 连续 3 轮修复后仍有阻塞项未清零；④ 用户明确指定仅做只读审查（read-only review）。此时用大白话说明现状、分歧点与建议方案，等待人类决策。
- **已对齐最新 `origin/<base>` + 零阻塞 + 本地 preflight 全绿 + 远程 CI 全绿**：宣告 `merge-ready`，在对话内一次精简汇报基线对齐结果、已自动修复的问题清单、最新 commit、验证证据与剩余说明，交由人类决定合并。

## 4. 硬红线

- **绝不代替用户执行 `gh pr merge`**，除非当次明确授权。
- 禁止 `--no-verify`、禁止对 `main`/`master` 执行任何强推；未合并 PR 分支在 rebase 对齐基线后允许使用 `git push --force-with-lease`（禁止裸 `--force`），追加修复提交优先常规 `git push`，均属可逆操作，无需二次审批。
- 禁止在 `merge/upstream-*` 或含 merge commit 的分支上用普通 `git rebase` 扁平化合并历史。
- 默认在对话内精简输出；仅高风险或用户要求时发 PR comment。
