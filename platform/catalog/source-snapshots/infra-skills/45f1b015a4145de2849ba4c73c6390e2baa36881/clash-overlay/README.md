# clash-overlay

ClashX 订阅 + overlay 合并。源码 owner 是本目录；入口见 [SKILL.md](SKILL.md)。

独立仓 `youxuanxue/clash-overlay` 已退役。新机器：

```bash
bash clash-overlay/bootstrap.sh
```

改规则只编辑 `custom/overlay.yaml`，然后 `python3 scripts/merge_clash_config.py --reload`。
订阅快照与 merge 产物留在 `~/.config/clash`，不入库。
