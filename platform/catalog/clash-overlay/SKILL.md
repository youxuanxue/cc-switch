---
name: clash-overlay
description: >-
  Use when editing ClashX overlay rules, Cursor/GFW-Gate/Edge proxy groups,
  subscription merge drift, Clash system-proxy routing, or installing
  clash-overlay on a new Mac.
---

# Clash overlay

ClashX 订阅与本机 overlay 的合并 owner。改分流只编辑 `custom/overlay.yaml`，再用
`scripts/merge_clash_config.py` 写回 merged 配置。不要手改 `~/.config/clash/shadowsocks_*.yaml`。

独立仓 `youxuanxue/clash-overlay` 已退役；本目录是唯一源。

## 运行时布局

```text
clash-overlay/                 ← 本 skill（git SSOT）
├── custom/overlay.yaml
└── scripts/merge_clash_config.py

~/.config/clash/
├── custom/  → 本目录 custom/
├── scripts/ → 本目录 scripts/
├── subscription/raw.yaml      ← 本机订阅快照，不入库
└── shadowsocks_*.yaml         ← merge 产物，不入库
```

新机器：

```bash
bash clash-overlay/bootstrap.sh
```

它会把 `~/.config/clash/{custom,scripts}` 链到本 skill，并安装自动 merge / Edge 健康检查 LaunchAgent。

## 代理组

| 组 | 用途 |
|---|---|
| **Edge-Fingerprint** | TokenKey / Anthropic / OpenAI → Hetzner edge Trojan `:8443`（uk1/uk2/us4/us5）；不稳时可手动切 **Airport** 兜底。口令在本机 `custom/edge-trojan.local.yaml`（gitignore），见 `.example` |
| **Cursor** | 手动 `select`：默认 DIRECT，可切 GFW-Gate / Edge / Airport |
| **GFW-Gate** | `Airport → Edge` fallback |
| **Airport** | 机场入口；流量用尽时切 **REJECT** |
| **Final** | 手动兜底：Edge / DIRECT / Airport |
| **Proxy** | 机场节点列表（订阅自带，勿删） |

`cursor.sh` / `cursor.com` 走 **Cursor** 组。默认 DIRECT，菜单里可手动改通道并保持。

## 改规则

只改 `custom/overlay.yaml`，然后：

```bash
python3 clash-overlay/scripts/merge_clash_config.py --reload
python3 clash-overlay/scripts/merge_clash_config.py --check
```

脚本解析 `CLASH_DIR`（默认 `~/.config/clash`）。若 `custom` / `scripts` 已是指向本 skill 的 symlink，也可跑 `~/.config/clash/scripts/merge_clash_config.py`。

ClashX 更新订阅后：

```bash
bash clash-overlay/scripts/post-subscription-update.sh
```

`check-and-merge` LaunchAgent 会在约 5 分钟内自动补 merge。日志：`/tmp/clash-merge-overlay.log`。

## 验证路由

ClashX **未开系统代理**时，多数 App 不走这些规则。验证请显式走本地端口：

```bash
curl -x http://127.0.0.1:7890 -o /dev/null -w '%{http_code}\n' https://github.com
```

## 禁止事项

- 不要手改 merge 产物或把 `subscription/raw.yaml` 提交进 git（含机场密码）。
- 不要再克隆或更新 `~/Codes/clash-overlay`。
- OpenAI / Anthropic 域名已在 overlay 里指向 **Edge-Fingerprint**；不要再用 `chatgpt0-clash-openai-rules` 另打一条平行规则，除非在查历史残留。

## 相关 skill

- [lightsail-fingerprint-proxy](../lightsail-fingerprint-proxy/SKILL.md) — Edge SOCKS 隧道与出口 IP
- [chatgpt0-launcher](../chatgpt0-launcher/SKILL.md) — ChatGPT Desktop 走同一条 Edge 链

细节与组说明见 [custom/README.md](custom/README.md)。行为以 `custom/overlay.yaml` 与 `scripts/` 为准。
