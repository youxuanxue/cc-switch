---
name: host-clean
description: >-
  Use when isolating Go/Cargo build caches onto a dedicated cache root
  (e.g. /Volumes/DevCache), checking cache disk usage, or reclaiming stale
  Go/Cargo build artifacts without touching source repositories.
---

# Host Clean（Go / Cargo 缓存边界）

将 Go 与 Cargo 的构建缓存统一收口到一个独立缓存根目录（默认优先 `/Volumes/DevCache`，不存在时回退 `~/.cache/dev-boundary`，也可通过 `HOST_CLEAN_CACHE_ROOT` 或 `--root` 指定），并按过期天数安全回收构建产物。

## 常用命令

### 1. 初始化目录并注入环境变量

```bash
eval "$(python3 <host-clean-skill-dir>/scripts/host_clean.py env --init)"
```

导出的环境变量：
- `GOCACHE` / `GOMODCACHE` / `GOTMPDIR`
- `GOLANGCI_LINT_CACHE`
- `CARGO_TARGET_DIR`

### 2. 查看缓存占用与环境对齐状态

```bash
python3 <host-clean-skill-dir>/scripts/host_clean.py status --json
```

### 3. 安全回收过期构建缓存（先 dry-run 再执行）

```bash
python3 <host-clean-skill-dir>/scripts/host_clean.py clean --days 14 --dry-run
python3 <host-clean-skill-dir>/scripts/host_clean.py clean --days 14
```

默认仅清理 `go/build`、`go/tmp`、`golangci-lint`、`cargo/target` 下超过 `--days` 未修改的条目，不动 `GOMODCACHE`（需显式加 `--include-go-mod`），也不触碰任何源码仓库。

## 边界

- 只管理 Go / Cargo 缓存目录，不做后台 LaunchAgent、不做聊天会话清理、不做 Git worktree 自动删除。
