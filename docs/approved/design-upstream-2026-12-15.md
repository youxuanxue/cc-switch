---
title: 上游对齐与 fork 行为保留
status: pending
risk_level: high
approved_by: pending
---

# 上游对齐与 fork 行为保留

已授权在隔离分支整合并验证，主线合入和发布另行审批。固定 fork `5cbdbadbf`、上游 `19d8b21d2`、共同祖先 `7afceec14`；不以新版代码反推要保留的功能。沿用 [Skills Core 设计](design-skills-core.md)、[Cursor 官方认证](design-cursor-official-sessions.md) 和 [会话行为契约](../fork-session-contracts.md)。

## 状态与数据边界

- **数据库**：SQLite `user_version` 24 → 31 复用 `Database::apply_schema_migrations_on_conn` 的事务。旧开关及 `settings.skills_core_v1` 保留，新增 MCP/Skills 应用开关默认关闭。`proxy_config` 重建时只对缺失或空字段使用列默认值，迁移失败回滚版本和数据。用临时文件库验证重启，禁止在用户原库试迁移。上线前保存旧版本库备份；如新版本已经写库，不能仅降级二进制，应退出应用并经授权恢复对应版本备份。
- **凭证**：通用设置读取隐藏 Cursor 认证；写锁内保留后端最新凭证及 CLI 路径，只有专用接口可以替换或清除密钥。Antigravity 只有显式收录才新增账号，备份不可读时不切换。测试用模拟钥匙串和隔离主目录，不接触真实账号。
- **会话**：正文搜索默认关闭，显式开启才在本机建立含正文的 SQLite 索引。`sync_session_index` → `search_session_content(query, providerIds, requestId)` 返回匹配与片段；取消用请求 ID，关闭用 `clear_session_index` 取消任务并清除数据库和附属文件。删除前复核活体和 Codeg 保护，探测失败不删除；成功后同步失效缓存、索引及别名，进行中的旧读取不得写回。Antigravity 只有路径与会话 ID 匹配的 CLI 导出记录可单独确认删除，批量和闲置清理一律排除。
- **技能**：Core 开启后沿用库成员和在用 Agent 单一写入，旧矩阵不能接管。迁移前检查目标、来源和投影归属，冲突拒绝，失败回滚；ZIP 与目录均走批量导入。不从发现页自动提升为 catalog-managed。

## 验收迁移

- Skills Core 集成测试从 `src-tauri/tests/skills_core.rs` 移到 `tests/integration/skills_core.rs`（相对 `src-tauri/`），由 `integration/main.rs` 收集。旧面板的存储、打开目录、缓存刷新、同步结果和 ZIP 导入分别在 `SkillStorageLocationSettings.test.tsx`、`SkillsCorePanel.test.tsx`、`SkillsPageInstall.test.tsx` 与 Rust 回滚测试覆盖。保留 `registeredCommands.test.ts` 的未引用检查，用精确清单及 `skillsCompatibility.test.ts` 验证旧面板退役后仍需兼容的绑定，不通过假调用恢复第二套写入。
- Pi 表单测试随上游拆分到 `PiProviderForm.*.test.tsx`；火山 Agent Plan 保留独立地址与完整目录。默认工作台仍为统一供应商，官方认证入口测试通过实际切换分类进入。保留 Pi 设默认及改模型的两次 IPC 断言。
- Codex 官方窗口测试迁入 `src-tauri/src/codex_config/tests.rs`；旧会话缺少 provider 时，每次扫描在缓存之外重新判定，不重写原会话。Gemini 原生发现保留精确 URL 和专用请求头，兼容新返回格式和非对话模型过滤。
- Playwright 使用已完成引导的用户状态，保留 `tests/fork-contract-reporter.ts` 全部必测 ID；锁定的 Cursor 会话同时验证普通态和批选态，以及单删和批删均未发出。语言完整性由 `localeParity.test.ts` 覆盖所有语言，Cursor 键与插值仍有专门断言。未提供本地译文的 fork 新键使用英文。

验证步骤和剩余边界见 [US-006](../../.testing/user-stories/stories/US-006-upstream-integration.md)。
