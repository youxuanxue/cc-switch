# Clash 自定义配置

主配置 **`shadowsocks_1856687.yaml`** 由订阅 + 本目录 overlay **自动生成**，不要手改生成文件（ClashX 更新订阅会覆盖）。

## 多机同步

本目录由 [infra-skills](https://github.com/youxuanxue/infra-skills) 的 `clash-overlay` skill 维护。新机器：

```bash
git clone <infra-skills-remote> ~/Codes/infra-skills
bash ~/Codes/infra-skills/clash-overlay/bootstrap.sh
```

改规则后在 infra-skills 提交；其他机器 `git pull` + `merge_clash_config.py --reload`。

## 工作流

```bash
# 1. ClashX 菜单 → 更新订阅（会写入机场原始 yaml）
# 2. 把最新订阅复制为 SSOT（文件名以 ClashX 实际为准）
cp ~/.config/clash/01856687-ed72-4162-b1a1-44c199a00d05.yaml \
   ~/.config/clash/subscription/raw.yaml

# 3. 合并 overlay 并写回主配置
python3 ~/.config/clash/scripts/merge_clash_config.py --reload

# 4. 校验未漂移
python3 ~/.config/clash/scripts/merge_clash_config.py --check

# 5. 安装自动 merge + Edge 健康检查（LaunchAgent，每 5 分钟）
bash ~/.config/clash/scripts/install-clash-agents.sh
```

首次使用可 `--bootstrap` 从本地快照创建 `subscription/raw.yaml`。

**自动 merge**：`check-and-merge.sh` 每 5 分钟检测 drift；ClashX 覆盖 merged 文件后会自动从订阅快照重建 overlay。日志：`/tmp/clash-merge-overlay.log`。

## 代理组说明

| 组 | 用途 |
|---|---|
| **Edge-Fingerprint** | TokenKey / Anthropic / OpenAI → Hetzner edge Trojan `:8443`（`edge-uk1/uk2/us4/us5-hz`，不计机场流量）；不稳时可手动切 **Airport** 兜底。`prod` 无公网代理口，不进本组 |
| **GFW-Gate** | GFW 列表域名：`Airport → Edge` fallback（Airport=REJECT 或节点全挂时自动走 Edge） |
| **Cursor** | 手动 `select`：默认 DIRECT，可切 GFW-Gate / Edge-Fingerprint / Airport |
| **Airport** | 机场入口；流量用尽时切 **REJECT**（GFW 流量改走 Edge，不再黑洞） |
| **Final** | 手动兜底：`Edge-Fingerprint`（默认）/ `DIRECT` / `Airport`；未匹配规则见 `MATCH,GFW-Gate` |
| **Proxy** | 机场节点列表（订阅自带，勿删） |

### Edge-Only 模式（替代 oh1-us3-split.yaml）

在同一主配置中：

1. **Airport** → 选 **REJECT**
2. （可选）**Final** → 选 **Edge-Fingerprint**（overlay 已把 `MATCH` 设为 `GFW-Gate`，漏网外网域名在 Airport REJECT 时会自动 fallback Edge）

效果：AI/TokenKey 走 Edge；显式 GFW 列表与 **MATCH 兜底** 均经 **GFW-Gate**（Airport 拒绝 → Edge）；国内域名仍由订阅 DIRECT 规则覆盖。

### 系统代理与 Clash 关系

ClashX **未开系统代理**时，浏览器/Safari/大部分 App **不会**走 Clash，而是直连出口——所以 GitHub 可能「不经过 Clash 也能访问」。只有显式配置代理（系统代理、`HTTP_PROXY=127.0.0.1:7890`、或 App 内代理设置）的流量才受规则约束。验证路由请用：

```bash
curl -x http://127.0.0.1:7890 -o /dev/null -w '%{http_code}\n' https://github.com
```

### tokenkey.dev HTTPS

- **`api.tokenkey.dev` / `api-us*.tokenkey.dev`**：Let's Encrypt 正常，HTTPS 可用
- **apex `tokenkey.dev`**：源站无 TLS 证书，HTTPS handshake 失败（HTTP 200 正常）
- overlay 规则：`tokenkey.dev` apex → DIRECT；子域 → Edge

API 客户端请使用 `https://api.tokenkey.dev` 或区域子域，不要用 apex HTTPS。

### Edge 健康检查

`clash-edge-health.sh` 每 5 分钟经 ClashX API 对四路 Hetzner Trojan 做 delay 探针；连续失败达阈值后 **仅状态变化时** 发 macOS 通知（`terminal-notifier`，发送方 Clash Edge，点击打开日志）。日志：`/tmp/clash-edge-health.log`。

## 已知限制

### Anthropic 连通性测试

`GET https://api.anthropic.com/` 返回 **404** 是正常 banner，不是 IP 污染。应测（经 Clash mixed-port，且 **Edge-Fingerprint** 已选某 `edge-*-hz`）：

```bash
curl -x http://127.0.0.1:7890 -H "x-api-key: fake" https://api.anthropic.com/v1/models
# 期望 401 invalid x-api-key
```

不再依赖本机 Lightsail SOCKS `:1107`；口令在本机 `custom/edge-trojan.local.yaml`（见 `.example`），不入库。

### Hysteria2 / AnyTLS 节点

ClashX 1.x **不支持** Hysteria2；当前订阅无 HY2 节点时可忽略。

## 改规则

只编辑 **`custom/overlay.yaml`**，然后重新跑 merge 脚本。
