---
title: CC Switch Platform：离线迁移与接管边界
status: approved
approved_by: feng
risk_level: high
---

# CC Switch Platform：离线迁移与接管边界

目标：新机器通过 CC Switch 获取个人工作能力，不需要长期维护旧源码 checkout。项目在没有桌面程序、网络、个人 HOME 的 CI 中仍能按相同版本执行门禁。沿用 [Skills Core](design-skills-core.md) 的工作台与投影语义，最终收回三个旧仓库的作者权和写入权。**本原型不改变默认来源、不自动接管或归档。**

## 责任与数据

| 事实 | 唯一维护者和约束 |
| --- | --- |
| 技能来源与推荐 | 迁移后为 CC Switch 的发行 catalog。兼容 v1；原样保留外源 Git SHA 和路径，`self` 与清单同版发布。发行摘要只随清单、包相对路径、内容和执行位变化，不随无关 UI 提交变化。禁止操作未上架条目。 |
| 已安装工作集 | 现有 `skills_core_v1` 账本；`catalog-managed` 跟随总开关，`local-draft` 不自动升级或转正。桌面和 CLI 使用同一 Core；安装不等于授权执行。 |
| 设备状态 | Agent 名单、路径、缓存、marker、授权与调度在目标机器重建。传递成员、来源、版本、摘要和跟随意图，不直接覆盖目标机 SQL 或目录；草稿须单独选择并加密。秘密仅用本机引用。 |
| 研发治理 | 平台发布独立离线治理包（宪法、规则、生成器、hooks、preflight、review 工具及 schema）。项目选定 `版本 + 摘要 + 生成器契约`；旧 gitlink 仍为迁移前权威。双锁冲突、缺包、摘要漂移均停止，不回退全局最新版。 |
| 项目接入 | 按项目锁生成工作区规则、`AGENTS.md` 受管块和项目 skill 链接，保留用户正文和项目 wrapper。项目不引入 CC Switch 整仓 submodule。 |
| 基础设施 | 按操作而非按 Skill 授权。只读样本不接触真机；联网或敏感探测须明确选定范围；写配置、重启须单次确认；删除、密钥、云资源和持久调度须批准精确计划。后端固定操作和最低风险，声明只能收紧。默认拒绝未知操作，不提供任意命令执行。 |

## 状态机与回退（生产设计，未切换）

`冻结来源 → 离线核对 → 预览冲突 → 人工确认 → 旧写入者停写 → 单一写入事务 → 核对结果 → 允许退役`

- **来源**：按固定 Git 对象取清单与包；保存祖先关系、许可证、执行位和内容证明。旧 infra 多版本分别保留；不得自动迁移未上架的 `secrets-bundle`、`gemini0-launcher`。生产版改用可离线校验的发行物，验收脚本的作者仓库参数不是运行时配置。
- **交接**：先按资源、Agent 识别旧同步、hooks、LaunchAgent、Twin 与快照恢复写入者。验证真实停写后才改变投影。marker 是派生值，不能证明旧任务停写；未验证则不移交。保护外来文件和目录，拒绝同名异内容、越界和非预期链接。旧 Claude 整目录链接和新逐项链接不能同时维护。
- **事务**：桌面、CLI、云恢复共用跨进程锁，锁内核对审批绑定的设备、动作、前态、参数、实现摘要、时效和一次性标识。写恢复日志、暂存、校验、提交、重建派生输出。失败恢复原库、账本及链接，验证后才允许旧 writer 恢复；不可逆操作独立审批，不承诺虚假回滚。原型没有执行器。
- **验收顺序**：catalog 与治理包可并行验证，设备写入须等待双方契约稳定。按项目逐一验证 CI、云端 bootstrap、worktree、`wts`、hooks 和固定路径；在独立新机完成全量冷启动、重复执行、中断恢复后再删除旁路。旧仓库无活动作者、CI、运行时、外源 pin 或项目依赖后，另行授权归档，保留历史，不删除。

## 原型接口：显式清单检查，不是接管命令

`cc-switch skills doctor --platform --json --catalog <文件>` 在 `Database::init()` 前分流。只读取指定 YAML 与 `self` 包；不调用 Git、不读写工作台、不探测主机或执行脚本。沿用 Rust 的 `CatalogFile` 和 Git 来源检查；附加的发行校验不改变既有安装器对历史输入的接受范围。无 schema 的旧输入可含 `repo/revision`；正式 v1 只允许 `schema/skills`，检查名称顺序及唯一性、路径、必填字段和包身份。离线模式不证明 Git 跟踪、远端存在或安装状态。

v2 只给技能增加 `capabilities` 预览。只允许 `host-clean` 声明 `host-clean.doctor`（R0、`none`，仅固定样本）及 `host-clean.apply`（R3、`manual_plan`，禁用）。R1/R2 分别至少需要 `explicit_scope` / `confirm_once`。所有操作均 `executable: false`，禁止传入命令。生产安装器在统一执行授权前不得消费 v2 作为执行许可。

返回 `schema: 1, scope: platform_catalog, execution_enabled: false`。退出 0 表示本地清单检查通过（`git_packages_verified: false`），1 表示策略或身份阻断，2 表示参数、格式或读取问题；失败仅返回固定原因码。不会根据成功码自动执行移交。

## 原型验收：离线演练

在 CC Switch 根目录执行（macOS，Python 3、Git，Rust 依赖已缓存）：

```sh
cargo build --offline --locked --manifest-path src-tauri/Cargo.toml --bin cc-switch
python3 -I scripts/rehearse-platform.py --skills /path/to/agent-skills --rules /path/to/dev-rules
```

验收脚本只从本地 Git 固定对象取输入，不扫描工作区或调用外源下载。只使用自己编译的可信二进制。两个临时 HOME 使用真实 `skills open/install/sync/doctor`；第一台选 Cursor，第二台选 Codex。只转移所选成员意图，显式选定设备，不复制数据库。核对真实链接目标和内容摘要、重复同步、升级拒绝覆盖脏副本、治理摘要漂移拒绝和高风险 push 停线。任一断言失败非零退出。

范围限制：演练不等于 WebDAV/S3 恢复，不执行任意项目脚本或主机操作。既有 Core 在无待升级版本时可以跳过脏副本检查，legacy doctor 同名计数也不能证明归属；生产切换前必须独立验证每个包和目标。验收得到的 `production_cutover: false` 不可用作接管授权。
