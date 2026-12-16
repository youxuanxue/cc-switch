---
title: WorkBuddy 原生供应商管理
risk_level: high
status: approved
approved_by: user-chat-2026-12-16
---

# WorkBuddy 原生供应商管理

## 用户操作与范围

在应用列表选择 WorkBuddy，沿用供应商卡片新增、编辑、启用和删除供应商。统一供应源可勾选 WorkBuddy。在 WorkBuddy 中继续选择内置模型或已启用供应商的自定义模型。用户只需在 CC Switch 更新一次，重启 WorkBuddy 后即可看到新的自定义模型。为避免多个供应源的同名 ID 冲突，沿用 Claude 和 Codex 的单一当前供应商规则。会话、MCP 和技能管理独立于本次模型配置需求。

## 数据和接口

| 位置 | 内容 |
| --- | --- |
| `AppType::WorkBuddy` 和前端 `workbuddy` | 应用注册、供应商列表、当前供应商和切换 |
| `UniversalProvider.apps.workbuddy` | 旧数据默认关闭，首次接管本机现有 TokenKey 时显式启用 |
| `providers` 的 `workbuddy` 行 | 复用现有 `settings_config` 和当前供应商标志。统一子供应商从 `baseUrl`、`apiKey` 和 `meta.stackModels` 生成 |
| `~/.workbuddy/models.json` | 只写入 CC Switch 当前供应商生成的自定义模型。WorkBuddy 原生内置模型由 WorkBuddy 自己的产品配置合并，不写入此文件 |

复用 Tauri `upsert_universal_provider(provider)`、`sync_universal_provider(id)` 和现有供应商 CRUD、切换命令。沿用成功结果和字符串错误，错误只含应用名和恢复操作。普通保存刷新当前供应商，编辑其他供应商仅更新对应记录。显式切换时应用目标供应商。

```mermaid
sequenceDiagram
    participant UI as CC Switch
    participant S as ProviderService
    participant W as WorkBuddy
    UI->>S: 保存当前配置或切换供应商
    S->>S: 校验目录、归属、地址和冲突
    S->>W: 私有权限原子写入 models.json
    W->>W: 重载自定义模型
    S-->>UI: 返回结果或可重试错误
```

## 实施顺序与验证

1. 注册应用和统一供应源选项，复用现有配置表单与模型目录。所有入口共用 Rust 写入逻辑，避免引入系统常驻任务。直接改 SQLite 的外部工具须通过应用保存命令才能触发配置写入。
2. 在同一把写锁下重读配置并原子替换 WorkBuddy 自定义模型文件。文件中的旧自定义模型、旧 TokenKey 模型和其他供应商模型都由新的 CC Switch 配置取代。WorkBuddy 原生内置模型不在该文件中，继续由 WorkBuddy 运行时合并。写入失败时保留原文件并允许重试。重启 WorkBuddy 后验证模型清单。
3. 用 Playwright 验证应用选择、普通保存、切换和停用。核对 WorkBuddy 内置模型在重启前后仍可选，CC Switch 自定义模型与当前目录一致。验证成功后清理旧 LaunchAgent 和旧同步脚本，失败则恢复旧配置及服务。

## 运行原型

运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib workbuddy_save_and_switch`。原型在临时目录中使用模拟凭据，验证两种协议、模型删除、密钥轮换、同名跨供应商切换，以及用新 CC Switch 配置替换旧自定义条目。当前阶段限于 Rust 配置转换与文件写入。
