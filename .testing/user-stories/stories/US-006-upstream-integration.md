# US-006-upstream-integration

- ID: US-006
- Title: 升级时保留本机配置、技能和会话保护
- As a: 已配置统一供应商、Skills Core 和会话的用户
- I want: 更新后继续使用原有配置，只有显式操作才更改账号或建立正文索引
- So that: 不丢失本机状态，不误删活动会话，不向其他应用泄露密钥
- Trace: [上游整合边界](../../../docs/approved/design-upstream-2026-12-15.md)、[会话契约](../../../docs/fork-session-contracts.md)
- Risk Focus: 逻辑错误（版本、默认值、命令选择）；行为回归（工作台、投影、恢复）；安全（密钥、删除、索引）；运行时（并发、回滚与重启）。

## Acceptance Criteria / Assertions / Linked Tests

1. AC-001（正向、失败回退）：临时旧库含 Core 状态和空代理字段。遇到坏行时版本和旧数据不变；纠正坏行并重启后保留原配置及技能状态，空字段取默认值。`src-tauri/src/database/schema.rs::fork_v24_migration_rolls_back_then_preserves_core_and_proxy_on_reopen`。
2. AC-002（凭证）：旧设置保存不回放已清除的 Cursor 密钥，查询不自动收录未管理账号，备份不可读则中止切换。`src-tauri/src/settings.rs::us003_generic_settings_commit_does_not_restore_an_explicitly_cleared_cursor_key`、`src-tauri/src/services/agy_account/tests.rs::status_reports_an_uncollected_login_and_import_collects_it`、`an_unreadable_stash_stops_the_switch_and_is_kept`。
3. AC-003（会话）：索引关闭或源已删除后不允许并发旧任务重建；侧栏不可读取时拒绝清理。`src-tauri/src/session_manager/search.rs::deleted_source_cannot_be_reinserted_by_an_in_flight_load`、`disabling_while_a_writer_waits_for_the_lock_keeps_the_index_deleted`、`src-tauri/src/session_manager/codeg.rs::unreadable_sidebar_is_not_an_empty_snapshot_or_permission_to_prune`；前端 `tests/e2e/session-actions.spec.ts::@fork-session-cleanup-probe-failure` 与其他必测旅程。
4. AC-004（回归）：技能只投影到已选 Agent，迁移失败不覆盖外来目录，既有 Pi 默认模型和 Codex 恢复行为不丢失。`src-tauri/tests/integration/skills_core.rs::claude_and_cursor_are_independent_per_skill_projections`、`src-tauri/src/services/skill/tests.rs::core_storage_refuses_foreign_targets_and_rolls_back_persistence_failure`、`tests/e2e/pi-default-provider.spec.ts::sets Pi defaults and changes the model on the default provider through the real UI`、`tests/e2e/session-actions.spec.ts::@fork-session-codex-resume-provider`。

## Evidence / Status

- `PREFLIGHT_BASE=5cbdbadbf52b6222422c05832cf39d8ba0f380b8 bash scripts/preflight.sh`：隔离合并工作树通过。Playwright 使用真实 Chromium 和测试 IPC；Rust 另测数据库、文件系统与进程。实际 CLI 在临时 home 验证未开张拒写、Cursor 独立投影、Claude 加入共享库和旧 token 拒绝。
- Status: InTest。原生桌面终端聚焦、真实钥匙串、外部付费服务及远端 CI 未通过此次本地验收验证。
