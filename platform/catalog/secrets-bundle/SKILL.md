---
name: secrets-bundle
description: >-
  Use when packing or restoring high-value Mac secrets/state across machines
  via AirDrop (cc-switch.db, CLI auth/config, ssh key, zshrc, Documents/keys, Documents/important),
  setting up the daily Desktop pack LaunchAgent (3-day retention), syncing the
  latest .enc into iCloud Drive (single latest copy), storing the pack
  passphrase in the login keychain for unattended daily runs, or explaining
  secrets-bundle pack/apply/daily/watch/keychain. Not for session histories,
  Clash subscriptions, or live DB sync.
---

# Secrets bundle (AirDrop pack / apply)

方案 A：把**小而高价值**的密钥与状态打成加密包，AirDrop 到另一台 Mac，再自动覆盖到允许清单里的路径。

本 skill 是该流程的唯一 owner。密钥密文与 `BUNDLE` 产物**永不入库**。

## 进包清单（`manifest.json`）

白名单覆盖本机 **agent CLI 配置/密钥**、shell、`~/.config` 切片、cc-switch、codeg（**不含会话**）。完整路径以 `manifest.json` 为准，大类：

| 类别 | 例子 |
| --- | --- |
| Shell | `~/.zshrc` / `.zshenv` / `.zprofile`、`~/.local/bin/tokenkey-cli-env` |
| cc-switch | `cc-switch.db`、`settings.json`、agy TokenKey `settings.json`（无 `conversations/`） |
| codeg | `~/.config/codeg/gh-token` |
| `~/.config` | `cc0/env`、`opencode.jsonc`、`gh/*`、`gcloud` ADC、Clash `edge-trojan.local.yaml` |
| Claude / Codex / Gemini / Grok | auth、settings、config、TokenKey `.env` |
| Pi / CodeBuddy / Kiro / Kimi | settings / models / cli.json / region |
| Cursor CLI | `cli-config.json`、`argv.json`、`mcp.json`（无 chats） |
| SSH | `config`、`known_hosts`（`kind=merge-lines` 合并）、`id_ed25519`、`tokenkey_node1_local` |
| Keys / materials | `~/Documents/keys`、`~/Documents/important`（`kind=dir` 整目录展开；跳过 `.DS_Store`；apply 只 upsert 不删本地多余文件） |
| Legacy vault | `~/codes/keys`（仅兼容旧 `.enc` 的 apply；新打包以 Documents 为准） |

**故意不进包**：`backups/`、sessions/conversations/logs/cache/memory、各 CLI 会话 sqlite、高频 UI state（`ide_state` / `user-state` / 通用 `state.json`）、skill/marketplace 树、Clash 订阅 raw。

## Pack（源机）

尽量先退出 **CC Switch / grok / codex / agy**。`cc-switch.db` 会用 SQLite backup API 做快照；其它 writer 仍建议停掉。

```bash
python3 secrets-bundle/scripts/secrets_bundle.py list
python3 secrets-bundle/scripts/secrets_bundle.py pack
# 或：
secrets-bundle/scripts/secrets-bundle-pack -o ~/Desktop/secrets-bundle.tar.gz.enc
```

口令（**从不打印**；优先级从上到下）：

1. `--passphrase`
2. 环境变量 `SECRETS_BUNDLE_PASSPHRASE`（测试 / 临时）
3. **登录钥匙串** item（`service=secrets-bundle`，推荐无人值守）
4. 终端两次输入 / Aqua 弹窗

macOS **不能**程序化读取本机登录密码明文。若希望口令与登录密码相同，用 `keychain set` 时自己输入同一字符串存入钥匙串即可。

默认输出：`~/Desktop/secrets-bundle-<本地日期时间>.tar.gz.enc`（`0600`）。用 AirDrop 传该文件；口令走另一通道（当面 / 1Password）。

成功 pack 后会刷新 `~/.cache/secrets-bundle/watch-state.json` 基线（可用 `--no-baseline` 关掉），并默认把密文包同步到 iCloud（见下）。

强制（不推荐）：`--force` 在检测到 writer 进程时仍打包。

## iCloud 最新副本（默认开启）

`pack` / `daily` / `watch` 成功后，把 `.enc` 复制到：

`~/Library/Mobile Documents/com~apple~CloudDocs/secrets-bundle/secrets-bundle-latest.tar.gz.enc`

并删除该目录里其它 `secrets-bundle-*.tar.gz.enc`（只留这一份最新密文）。口令不进 iCloud。

- 关掉：`--no-icloud-sync`
- 覆盖目录（测试/自选路径）：`--icloud-dir <path>`
- iCloud Drive 根目录不存在时：**本地打包仍成功**，打印 `WARN` 并跳过云端副本（`schedule status` 可看状态）

## 每日自动打包（桌面 + 保留 3 天）

```bash
# 手动跑一次：生成今日包 ~/Desktop/secrets-bundle-YYYYMMDD.tar.gz.enc，并删掉逾 3 天的包
python3 secrets-bundle/scripts/secrets_bundle.py daily
# 改保留天数：
python3 secrets-bundle/scripts/secrets_bundle.py daily --keep-days 3

# 安装每天 09:30（本机 Aqua）LaunchAgent → 跑 daily
python3 secrets-bundle/scripts/secrets_bundle.py schedule install --activate
# 或： --hour 20 --minute 0 --keep-days 3 --activate
python3 secrets-bundle/scripts/secrets_bundle.py schedule status
python3 secrets-bundle/scripts/secrets_bundle.py schedule uninstall
```

`daily` 行为：

1. 清理桌面（或 `--output-dir`）上文件名匹配 `secrets-bundle-YYYYMMDD….tar.gz.enc`、日期早于保留窗口的包。
2. 若今日 `secrets-bundle-YYYYMMDD.tar.gz.enc` 已存在则跳过打包，仍刷新 iCloud 最新副本。
3. 否则 `--force` 打包（不退出 CC Switch 等 writer；LaunchAgent 还带 `SECRETS_BUNDLE_SKIP_QUIT=1`）。
4. 成功后刷新 watch 基线、同步 iCloud 最新副本，并再 prune 一次桌面旧包。

口令：优先钥匙串 / `SECRETS_BUNDLE_PASSPHRASE`（**不要**写进 plist）；否则 Aqua 弹窗。日志：`~/Library/Logs/secrets-bundle-daily.log`。

### 钥匙串口令（推荐无人值守）

```bash
# 交互输入两次口令后写入登录钥匙串（不回显、不打印）
python3 secrets-bundle/scripts/secrets_bundle.py keychain set
python3 secrets-bundle/scripts/secrets_bundle.py keychain status
# 删除：
python3 secrets-bundle/scripts/secrets_bundle.py keychain delete
```

`schedule status` 也会显示 keychain present/missing（不展示密文）。可选覆盖：`SECRETS_BUNDLE_KEYCHAIN_SERVICE` / `SECRETS_BUNDLE_KEYCHAIN_ACCOUNT`。

## 变更提醒（可选手动）

基线：`~/.cache/secrets-bundle/watch-state.json`（不入库）。

```bash
python3 secrets-bundle/scripts/secrets_bundle.py baseline
python3 secrets-bundle/scripts/secrets_bundle.py check
python3 secrets-bundle/scripts/secrets_bundle.py watch   # 有变更则弹窗确认后打包
```

`watch` 仍会退出 writer（除非 `SECRETS_BUNDLE_SKIP_QUIT=1`），输出带时分秒的文件名。`SECRETS_BUNDLE_ASSUME_YES=1` 可跳过确认框。

## Apply（目标机）

```bash
# 先 dry-run
python3 secrets-bundle/scripts/secrets_bundle.py apply \
  --input ~/Downloads/secrets-bundle-….tar.gz.enc --dry-run

python3 secrets-bundle/scripts/secrets_bundle.py apply \
  --input ~/Downloads/secrets-bundle-….tar.gz.enc
```

行为：

1. 检测 writer；未 `--force` 则拒绝覆盖。
2. openssl 解密 → 校验 `BUNDLE.json` 与每文件 sha256。
3. **只允许**当前 `manifest.json` 白名单路径（防篡改包写入任意目录）。
4. 覆盖前备份到 `~/.cache/secrets-bundle/backup/<ts>/`。
5. 原子 `os.replace` + 恢复 `mode`。`kind=merge-lines`（如 `known_hosts`）按行并集合并，本地已有 host+keytype 冲突时保留本地。`kind=dir` 白名单允许其下任意相对文件路径。

## 安全与限制

- 加密：`openssl enc -aes-256-cbc -pbkdf2 -iter 600000`（本机无 `age` 时的默认选择）。
- 包内路径相对 `$HOME`；拒绝 `..` 与绝对路径。
- 共享 OAuth refresh（如 Grok）可能让多机互相踢登录——接受风险或改各机登录。
- `~/.config/cc0/env` 覆盖后核对本机 egress IP。
- 不要把 `.enc` 或明文 tar 提交进 git。

## 验证

```bash
python3 -m unittest tests.test_secrets_bundle -v
```
