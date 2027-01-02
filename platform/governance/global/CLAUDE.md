# 全局工作宪法

源：CC Switch Platform 治理包（`platform/governance/global/CLAUDE.md`）；由 `cc-switch platform sync-global` 确定性分发至本机全局配置与软链镜像，禁止手工编辑消费副本。

## 1. 原则

产品聚焦、简洁、端到端体验；研发自动化优先、代码化/版本化。人类负责业务/架构取舍和不可逆操作的批准，其余自动执行。

## 2. 会话级硬纪律

- 研发与测试遵循平台工作流（product-dev）与验证纪律（test-philosophy）规则。
- 默认直接执行；只有该规则列出的停机情形才先问人。业务决策不猜测；同一问题连续 3 次失败暂停、等待人工介入。
- 提交、推送、PR、部署、发布前跑 preflight；失败修复重跑，禁止 `--no-verify`（紧急回滚除外）。
- 含 submodule 的仓库做 worktree 操作用 `git-worktree-submodule`（`wtree.py`）；其余可用 harness 原生 worktree。

## 3. SSOT 原则

- 反复靠自觉遗漏的约束必须加入 preflight / 机械检查。
- 全仓 SSOT：代码、文档/决策、多入口（CLI/Web/API/UI）与默认配置只保留一份真相；改边界/契约或新路径替代旧路径时，同 PR 同步关联处并清理退役路径，不留双轨。
- 平台技能与全局治理规则统一在 `cc-switch/platform/` 维护，通过本机全局配置（Antigravity 插件、`~/.claude/CLAUDE.md` + `~/.claude/rules/cc-switch/`、`~/.codex/AGENTS.md`）与本机软链镜像（`~/.cc-switch/platform/current/`，项目内 `.cursor/rules/cc-switch-*.mdc` 与 `.agents/skills/*` 写入 `.git/info/exclude` 不入 Git）分发；受管项目只提交离线 CI 门禁（`.cc-switch/governance/` 与 `.cc-switch/governance.lock.json`）。
- `platform/governance/governance.json` 版本号仅在离线门禁脚本（`governance/scripts/`、`governance/templates/preflight.sh`）或项目投影契约变更时递增，修改全局规则或内置技能不递增版本号。
- 项目自有规则统一写进 `AGENTS.md`（或 `.agents/rules/*.md`），项目自有技能统一放 `.agents/skills/<name>/SKILL.md`（跨工具默认生效，不再新增 `.cursor/skills/`）。

## 4. Memory 纪律（精品柜，非日志）

默认不写。仅同时满足「改变未来决策」「git/代码/规则查不到」「六个月后仍成立」才写。修复史/PR 状态留 git；一主题一条，写前合并/替换旧条；约 40 条为软上限。
