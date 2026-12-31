---
name: xj-review
description: >-
  Run xj-review code review to merge-ready state. Use for review/代码审查/PR review/diff review/merge-ready checks; runs mechanical gates first, auto-fixes clear defects and pushes PR updates, and never merges without user authorization.
---

# xj-review — 代码审查

对当前 PR、分支 diff、commit 范围或指定文件做证据驱动的代码审查，直到 `merge-ready`。未指定范围时审查 `origin/main...HEAD`。

## 1. 机械门禁先行

1. 先跑项目门禁并把输出当 ground-truth：`PREFLIGHT_BASE=origin/main bash scripts/preflight.sh`；无项目脚本时用 `.cc-switch/governance/templates/preflight.sh`。`FAIL` 直接作为高优先级 finding，`PASS` 的机械项不重复质疑。
2. 审查对象是 PR 时，用本 skill 自带的 [scripts/ci_wait.py](scripts/ci_wait.py) 等远程 CI，不盲目轮询：
   ```bash
   python3 <xj-review-skill-dir>/scripts/ci_wait.py <PR号> --repo <owner/repo> --expected-head <HEAD_SHA> --timeout 1800 --json
   ```

## 2. 本项目额外关注

常规的正确性、错误处理、测试质量按你的判断审；只报阻塞问题、真实缺陷、安全隐患、缺失验证，不做风格吹毛求疵。额外核对：

- **全仓 SSOT 反搜**：PR 涉及公共契约、新旧路径替代或抽象通用化时，用 diff 中的核心概念/旧路径定向 `rg` 全仓，查文档与决策台账滞后、旧脚本/旧路径未退场、并行入口（CLI/Web/API/UI）能力分裂、全局 Prompt/默认配置残留。命中给 `high`，要求同 PR 收口。
- **隐私**：私有 IP、个人本机路径、内部邮箱、密钥不得进仓。
- **静默吞错**：逐个判断 `|| true`、空 catch 是否掩盖真实失败。
- diff 很大或跨多个子系统时，可按维度（正确性 / 安全 / SSOT / 测试）并行分给子代理审查后汇总。

## 3. Finding 与自动修复闭环

每条 finding：严重度（`critical`/`high`/`medium`/`low`）、`file:line`、问题与影响、建议修法。

- **清晰可修的缺陷（默认直接修，不打扰人类）**：凡阻塞项（`critical`/`high`）或确定无疑的真实缺陷，且修复方案清晰、不涉及业务/架构取舍或不可逆外部副作用，**禁止中途停下请示“是否修复 / 是否推送”**。在当前未合并分支内直接集中修复、补齐回归测试、重跑完整本地门禁（`preflight`）、提交、更新 PR 正文并常规推送到当前 PR 分支；随后复审并等待新 `HEAD` 的远程 CI，自动闭环直到零阻塞（上限 3 轮）。
- **仅在需要人工裁决时才暂停**：① 修复涉及业务/产品/架构取舍、新增公共契约变更或意图不明确；② 触及不可逆外部副作用（生产部署、数据迁移、已 apply 的 DB schema 等）；③ 连续 3 轮修复后仍有阻塞项未清零；④ 用户明确指定仅做只读审查（read-only review）。此时用大白话说明现状、分歧点与建议方案，等待人类决策。
- **零阻塞 + 本地 preflight 全绿 + 远程 CI 全绿**：宣告 `merge-ready`，在对话内一次精简汇报已自动修复的问题清单、最新 commit、验证证据与剩余说明，交由人类决定合并。

## 4. 硬红线

- **绝不代替用户执行 `gh pr merge`**，除非当次明确授权。
- 禁止 `--no-verify`、禁止 `--force` 推主分支（在未合并 PR 分支上追加修复提交并常规 `git push` 更新 PR 属于可逆操作，无需二次审批）。
- 默认在对话内精简输出；仅高风险或用户要求时发 PR comment。
