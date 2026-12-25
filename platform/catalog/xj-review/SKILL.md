---
name: xj-review
description: >-
  Run xj-review code review to merge-ready state. Use for review/代码审查/PR review/diff review/merge-ready checks; runs mechanical gates first and never merges without user authorization.
---

# xj-review — 代码审查

对当前 PR、分支 diff、commit 范围或指定文件做证据驱动的代码审查，直到达到 `merge-ready` 状态。未指定范围时，默认审查 `origin/main...HEAD`（或最近 24 小时的提交）。

## 1. 机械门禁先行（确定性优于肉眼）

在做任何模型判断之前，先跑项目的确定性门禁并把其输出当作 ground-truth：

1. 若项目存在 `scripts/preflight.sh`（或等价门禁脚本），先运行：
   ```bash
   PREFLIGHT_BASE=origin/main bash scripts/preflight.sh
   ```
   无项目脚本时，运行治理包兜底入口 `.cc-switch/governance/templates/preflight.sh`。
2. preflight 报 `FAIL` 的项直接作为高优先级 finding，不靠肉眼跳过；已 `PASS` 的机械项不重复质疑。
3. 若审查对象是 PR，使用本 skill 自带的 [scripts/ci_wait.py](scripts/ci_wait.py) 等待远程 CI 结果，不盲目轮询：
   ```bash
   python3 <xj-review-skill-dir>/scripts/ci_wait.py <PR号> --repo <owner/repo> --expected-head <HEAD_SHA> --timeout 1800 --json
   ```

## 2. 风险分级与审查深度

风险分级遵循项目 `rules/product-dev.mdc`（`low` / `normal` / `high`）：

- **low / normal（`concise` 模式）**：只报阻塞问题、真实缺陷、安全隐患、缺失验证；不做风格吹毛求疵。
- **high（`full_conformance` 模式）**：额外对照 `docs/approved/` 审批基线、公共契约、状态迁移与回滚边界逐项核验。

## 3. 审查顺序（整体 → 逐层）

先通览整笔 diff 的净复杂度与设计一致性（聚焦、简洁、端到端一致、无多余抽象或死代码），再按四层逐一核查：

1. **Intent & Scope**：是否聚焦单一意图，有无夹带无关改动、遗留调试代码、TODO/HACK 或未清理的死代码。
2. **Code & Architecture**：逻辑正确性、边界与错误处理（禁止静默吞错）、状态一致性、契约同步（含 Web/API/CLI/测试对齐）。
3. **Repo-wide SSOT（全仓反向核对）**：当 PR 涉及公共契约/架构边界变更、抽象通用化或新旧路径替代时（低风险局部小修直接跳过），提取本次 diff 的核心概念、旧路径/旧命令、公共入口与配置项，用定向 `rg` 反搜全仓（不盲读全仓），重点核查四类漂移：① 文档/决策台账（`README*`、`docs/`、`docs/decisions/`）滞后；② 已被替代的一次性脚本/旧路径未同 PR 退场；③ 并行入口（CLI / Web / API / UI）对同一意图的校验、去重或能力分裂；④ 全局 Prompt/常量/默认配置残留旧业务硬编码。命中任一项给 `high` finding，要求同 PR 收口。
4. **Security & Privacy**：密钥/口令泄露、私有 IP/个人本机路径/内部邮箱、权限边界、路径穿越与注入风险。
5. **Validation**：正向/负向/回归测试是否真实覆盖行为（禁止存在性测试）；所有宣称通过的检查必须有真实运行证据。

## 4. Finding 格式与修复闭环

每条 finding 必须包含：**严重度**（`critical` / `high` / `medium` / `low`）、**位置**（`file:line`）、**问题与影响**、**建议修法**。

- **发现阻塞项（`critical` / `high`）或真实缺陷**：先向用户用大白话说明变更与问题清单；获准修复后集中修复、重跑完整门禁与复审，单轮上限 3 轮，避免反复拉扯。
- **零阻塞项 + 本地 preflight 全绿 + 远程 CI 全绿**：宣告 `merge-ready`。

## 5. 硬红线

- **绝不代替用户执行 `gh pr merge`**；合并必须由用户显式操作或当次明确授权。
- 高风险改动在推送前必须获得用户明确批准；禁止 `--no-verify` 或 `--force` 强推主分支。
- 默认在对话内精简输出审查结论；仅高风险或用户明确要求时才发 PR comment。
