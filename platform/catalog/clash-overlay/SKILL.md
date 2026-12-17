---
name: clash-overlay
description: >-
  Use when merging a local Clash/ClashX subscription with custom proxy/rule
  overlays, checking overlay merge drift, or verifying Clash local proxy routing.
---

# Clash Overlay

将 Clash / ClashX 订阅配置与本机自定义分流规则（`custom/overlay.yaml`）做确定性合并，避免手工修改生成后的订阅配置。

## 目录约定（本机运行时）

```text
~/.config/clash/
├── custom/overlay.yaml         ← 本机自定义分流与代理组 overlay（不提交私有节点/口令）
├── subscription/raw.yaml       ← 原始订阅快照（含订阅凭证，严禁入库）
└── <merged>.yaml               ← merge_clash_config.py 生成产物（不要手改）
```

## 常用操作

### 1. 修改分流后重新合并并重载

```bash
python3 <clash-overlay-skill-dir>/scripts/merge_clash_config.py --reload
python3 <clash-overlay-skill-dir>/scripts/merge_clash_config.py --check
```

脚本默认读取 `CLASH_DIR`（默认 `~/.config/clash`），通过 `--print-output` 可打印合并输出文件名。

### 2. 订阅更新后重新同步并合并

```bash
bash <clash-overlay-skill-dir>/scripts/post-subscription-update.sh
```

脚本会定位 `~/.config/clash/` 下最新更新的原始订阅 YAML，复制到 `subscription/raw.yaml` 并调用 `merge_clash_config.py --reload`。

### 3. 验证本地代理路由

ClashX 未开启系统代理时，多数命令行工具默认不走代理；验证请显式指定本地端口：

```bash
curl -x http://127.0.0.1:7890 -o /dev/null -w '%{http_code}\n' https://github.com
```

## 禁止事项

- 严禁把 `subscription/raw.yaml`、私人代理节点口令或真实私有 IP 提交进任何 Git 仓库。
- 严禁手工编辑合并产物；所有自定义分流改动都写入本机 `custom/overlay.yaml` 后重新 merge。
