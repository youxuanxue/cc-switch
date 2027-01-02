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

验收脚本只从本地 Git 固定对象取输入，不扫描工作区或调用外源下载。只使用自己编译的可信二进制。两个临时 HOME 使用真实 `skills open/install/sync/doctor`；第一台选 Cursor，第二台选 Codex。只转移所选成员意图，显式选定设备，不复制数据库。核对真实链接目标和内容摘要、重复同步、升级拒绝覆盖脏副本、治理摘要漂移拒绝和高风险 push 停线（注：高风险 push 机械停线已于 #88 改为人工批准）。任一断言失败非零退出。

范围限制：演练不等于 WebDAV/S3 恢复，不执行任意项目脚本或主机操作。既有 Core 在无待升级版本时可以跳过脏副本检查，legacy doctor 同名计数也不能证明归属；生产切换前必须独立验证每个包和目标。验收得到的 `production_cutover: false` 不可用作接管授权。

## 生产 Core 首片契约（2026-12-16 已裁决）

本首片交付生产级代码和隔离验收，不执行真实设备切换或旧仓库归档。范围是自包含 catalog/治理包、`catalog-managed` portable profile、项目锁与投影、统一审批和持久恢复，以及现有 Skills 页内的生产 UI。草稿跨机、秘密引用、`host-clean.apply` 真执行和新版云传输不在本首片；既有 WebDAV/S3、旧 writer 和默认 catalog 来源保持不切换。

### 发行、治理与项目锁

- 新发行证明算法为 `sha256-tree-v1`，独立于世袭 `content_hash`。规范编码包含排序后的 UTF-8 相对路径、文件长度、内容 SHA-256 和 executable bit，带域分隔与长度前缀；拒绝 symlink、特殊文件、特殊权限位、非规范路径和超限输入。mtime、绝对路径、枚举顺序、umask 和非执行权限位不进入摘要。
- 发行 envelope 固定 `version + digest`，包含 catalog 原文、self 包证明、来源 Git 对象/路径/模式与许可证结论。外源 Git 四元组原样保留；没有离线包时继续报告 `git_packages_verified: false`，不得伪报完整离线验证。
- 治理锁精确固定 `version + digest + generator_contract + legacy_gitlink`。审查并提交的项目锁是首版信任根，不引入发布签名。双锁、版本、摘要或生成器契约不一致，缺包或不可读均 fail closed；禁止回退全局最新版。
- 生成器是平台内置固定契约，不执行治理包传入的任意命令。`check` 只核对生成结果与固定门禁；`apply` 保留 `AGENTS.md` 用户正文、项目 wrapper 和外来文件，检测外部修改，重跑收敛。项目 skill 链接不进入全局 Skills 账本。

### Portable profile

- `portable-profile-v1` 只包含 catalog-managed 成员、安装时 source、成员/catalog revision、`sha256-tree-v1` digest 和全局 `follow_catalog`。不序列化 Agent 名单、本机路径、marker、device grant、缓存、调度或 secret。
- 旧账本缺逐成员 source 时，必须由用户显式提供对应 frozen catalog 重建并确认；禁止从最新 catalog 猜测回填。首片遇到 local-draft 默认拒绝导出，不自动升级或转正。
- 目标机重新选择 Agent 并计算本机 adapter 路径。plan 不写设备；apply 只接受精确 plan，重放已提交 profile 收敛为 no-op，但不能消费出第二笔写入。

### 公共入口与一次性审批

统一入口为 `cc-switch platform plan / approve / apply / recover / doctor`；发行与治理可用 `release verify`、`governance verify` 独立离线检查。既有 `skills doctor --platform` 保留为兼容只读接口。桌面 Tauri command 和 CLI 调用同一 `platform` Core，前端不得实现第二套审批、事务或 writer。

- `plan` 输出规范化 plan 文件与 plan digest，绑定 device、action、完整前态、release/governance/project/profile 参数、目标 Agent、固定 capability 计划和 implementation digest。
- `approve` 是人对精确 plan 的显式操作，生成设备本地、短时、一次性 grant。grant 绑定 `device/action/prestate/params/implementation digest/expiry/nonce`，任一变化、过期、跨设备或重放均拒绝。
- `apply` 是唯一正常写入口。桌面、CLI 和后续云恢复必须共用本机跨进程锁与锁序；锁内重算全部绑定值，消费 nonce 并在首个文件变更前持久化恢复记录。不得只依赖进程内锁、SQLite busy timeout 或 marker。
- `doctor` 严格核对包内容/执行位、逐 Agent 链接目标、账本、marker、旧 writer 证据和 pending operation。旧 writer 必须有 discover → quiesce → verify stopped 的适配器证据；无法枚举或验证即阻断。

### 持久事务与人工恢复

- operation-pinned 恢复记录保存前态证明、DB 安全快照、库目录/链接/marker 前态、staging、阶段与提交点。审批、device grant 和恢复记录均为本机状态，不参与云同步。
- 普通失败在可验证时恢复原态；进程死亡或状态不明时保持阻断，不自动前滚、回滚或恢复旧 writer。`recover` 先只读展示计划，`approve --operation … --direction … --plan-digest …` 和 `recover --execute`（另需 `--plan`、`--grant`）均须显式传入预览的 `--plan-digest`，锁内核验操作、日志、方向与实现绑定；变化后须重新预览并取得新 grant；恢复后重新核对完整目标态或原态，清理可重入。
- 在“全部写入完成、最终验证前”死亡同样保持阻断并等待人工恢复，这是本首片唯一契约。启动与 CLI 写操作前先检查未完成 operation。
- 验收必须包含真实子进程中断、桌面/CLI/恢复竞争、nonce 重放/过期/跨设备、外来文件与 Claude 整目录链接、双锁冲突、摘要漂移代码未执行，以及 `secrets-bundle` / `gemini0-launcher` 在旧启动路径和新路径均不自动迁移。

### 内容与边界

迁入内容必须由固定 Git 对象和 allowlist 构建，保留 provenance、执行位、NOTICE/许可证结论和多版本来源。未跟踪业务目录、`secrets-bundle`、`gemini0-launcher`、旧同步器、LaunchAgent、token launcher、auto-merge、skill-reflect、设备登记和持久调度不得进入运行时首包。首片测试不得读取或修改真实 HOME、真实项目或真实 LaunchAgent。

`platform/` 随公开仓库发布，不得包含私密数据：个人网络配置（`clash-overlay/custom/overlay.yaml`）按 `private-network-config` 排除；所有来源中的真实主机地址改写为 RFC 5737 文档地址、个人 HOME 路径改写为 `/Users/example`、非示例邮箱改写为 `owner@example.com` 并把其域名派生的组织名改写为 `example`。provenance 保留原始 Git blob，只允许声明 `redact-private-identifiers` 这一种脱敏变换。`check-platform-content.py` 与 Rust 校验机械拒绝非文档 IPv4、个人 HOME 路径和非示例邮箱。

## 契约增量：规则/技能本机软链化与离线门禁解耦（2027-01-02 已裁决）

为避免每次更新全局规则或内置技能（如 `xj-review`）都迫使所有受管项目开 PR，项目投影拆分为两层：

- **提交进受管项目 Git（低频）**：仅保留离线 CI 门禁 `.cc-switch/governance.lock.json` 与 `.cc-switch/governance/{governance.json,scripts/*,templates/preflight.sh}`。`governance.json` 版本号仅在离线门禁脚本或项目投影契约变化时递增，改动全局规则或内置技能不递增版本号。
- **本机全局配置与软链镜像（高频，零 Git diff）**：
  - `cc-switch platform sync-global` 原子更新固定镜像 `~/.cc-switch/platform/current/{catalog,cursor-rules}`，并同步各 Agent 原生全局配置（Antigravity 插件 `~/.gemini/config/plugins/cc-switch-platform/`、Claude Code `~/.claude/CLAUDE.md` 与 `~/.claude/rules/cc-switch/*.md`、Codex `~/.codex/AGENTS.md`）。
  - 项目内不再写入 `AGENTS.md` 受管块，也不再提交 `.cursor/rules/{product-dev,test-philosophy}.mdc` 或 `.agents/rules/{product-dev,test-philosophy}.md`（旧受管项目在一次升级 `apply` 时自动清理旧托管副本，保留用户正文与项目自有规则）。
  - 为兼容 Cursor IDE / Cursor CLI 与项目内 Skill 发现，`apply` 仅在本地创建 `.cursor/rules/cc-switch-*.mdc` 与 `.agents/skills/<name>` 软链指向 `~/.cc-switch/platform/current/`，并统一写入 `.git/info/exclude`。后续更新规则或技能只需本机同步，受管项目保持 0 diff、0 PR。
