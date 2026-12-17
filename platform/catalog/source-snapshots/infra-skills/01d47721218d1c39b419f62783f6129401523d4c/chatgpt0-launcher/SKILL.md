---
name: chatgpt0-launcher
description: >-
  Launch ChatGPT Desktop through the cc0 fingerprint proxy stack. Use for chatgpt0 egress, local HTTP/SOCKS proxy routing, QUIC bypass, fixed-IP verification, or reproducing the launcher.
---

# chatgpt0 launcher

Forces **ChatGPT Desktop** (`ChatGPT.app`, bundle `com.openai.codex`) through the same fingerprint SOCKS
chain that `cc0` / `claude0` / `codex0` use, with a verified fixed egress IP. This is the **transport/egress**
layer only — ChatGPT Desktop uses an **isolated `CODEX_HOME`** (`~/.config/chatgpt0/codex`) so
`~/.codex/config.toml` relay providers (TokenKey, etc.) do not affect the app. OpenAI OAuth / subscription
login for chatgpt0 is separate from Codex CLI credentials in `~/.codex`.

## Auth / config routing (mirrors claude0-here)

| Entry | Auth / provider | Egress | Config read |
| --- | --- | --- | --- |
| **`chatgpt0-here`** / **`chatgpt0-login-here`** | **Native ChatGPT OAuth** — `model_provider` / `model_providers.*` stripped; `TOKENKEY_*` unset at launch | fingerprint chain → `CC0_EXPECT_EGRESS_IP` | **`~/.config/chatgpt0/codex/config.toml`** (materialized from `~/.codex`, source never modified) |
| Native **`codex`** CLI / Dock **`ChatGPT.app`** | **Relay as configured** — e.g. TokenKey via `~/.codex/config.toml` | system default | **`~/.codex/config.toml`** |
| **`codex0`** (CLI only) | Relay as configured (same as native CLI) | fingerprint chain | **`~/.codex`** (transport-only) |

Same split as Anthropic: native **`claude`** keeps full **`~/.claude/settings.json`** (3p `ANTHROPIC_BASE_URL`); **`claude0-here`** strips those keys and forces 1p OAuth ([cc0-claude0-launcher](../cc0-claude0-launcher/SKILL.md)).

## How this differs from cc0/claude0 (read first)

| | `cc0` / `claude0` (Anthropic) | `chatgpt0` (ChatGPT Desktop) |
| --- | --- | --- |
| Layer touched | egress **and** auth (strips `ANTHROPIC_*` to force `/login`) | egress **and** provider config — strips `model_provider` / custom `model_providers.*` into isolated `CODEX_HOME` (strips `TOKENKEY_*` / `OPENAI_API_KEY` at launch) |
| Client | Claude Code CLI + Claude.app | **ChatGPT.app only** (no CLI wrapper) |
| Config / auth home | n/a (Claude profile) | **`~/.config/chatgpt0/codex`** — not `~/.codex` (TokenKey stays in `~/.codex` for Codex CLI) |
| Proxy into client | HTTP_PROXY env + Chromium argv | **same** |
| Direct SOCKS to client? | n/a | **never** — unset `ALL_PROXY`/`SOCKS_PROXY`; point at gost HTTP listener |
| gost forwarder | own/auto or shared `cc0-gost` | **reuses `cc0-gost`** — does not spawn its own |
| Egress params | `~/.config/cc0/env` | **same file** (single source of truth) |

Because the egress chain is shared, `chatgpt0` reads `CC0_SOCKS5`, `CC0_GOST_HTTP_*`, and
`CC0_EXPECT_EGRESS_IP` straight from `~/.config/cc0/env`. Switch the egress for **Anthropic, Codex, and
ChatGPT** in one step with `cc0-set-egress` (from [cc0-claude0-launcher](../cc0-claude0-launcher/SKILL.md)).

## Traffic shape

```text
ChatGPT.app (Electron)
  --proxy-server=http://127.0.0.1:11800 --disable-quic
  HTTP_PROXY/HTTPS_PROXY = gost
        ▼
  socks5://CC0_SOCKS5   (e.g. fingerprint SOCKS 127.0.0.1:1114)
        ▼
  public IP = CC0_EXPECT_EGRESS_IP
```

## Scripts

Canonical sources: **`chatgpt0-launcher/scripts/`**.

| Entry | Role |
| --- | --- |
| `~/.local/bin/chatgpt0` | ChatGPT **desktop** wrapper. Resolves `ChatGPT.app`, handles an existing instance (focus/restart/fail), verifies egress, then launches with proxy env **and** Chromium `--proxy-server`/`--disable-quic`. **macOS only.** |
| `~/.local/bin/chatgpt0-here` | Sources `~/.config/cc0/env`, then `exec chatgpt0`. Daily Desktop entry — **not** Dock / `open -a ChatGPT`. |
| `~/.local/bin/chatgpt0-login-here` | Installs OAuth browser shim if needed, reminds default-browser setting, then `chatgpt0-here`. Use for **first login** / Google OAuth. |
| `~/.local/bin/chatgpt0-oauth-open` | Helper: OAuth/login URLs → AdsPower profile via CDP; other URLs → fallback browser (Chrome). |
| `~/.local/bin/chatgpt0-codex-home-init` | Creates `~/.config/chatgpt0/codex/config.toml` (native OpenAI provider, no TokenKey). `--check` verifies drift. |
| `~/.local/bin/chatgpt0-verify-egress` | Mechanical check: ipify via SOCKS + gost, gost process, (when running) ChatGPT Chromium proxy argv + live connections to gost, **and chatgpt.com egress** through the path the app uses (gost or macOS system proxy). |
| `~/.local/bin/chatgpt0-clash-openai-rules` | Patch ClashX active config: add `cc0-fingerprint-oh3` (socks5 → `CC0_SOCKS5`) and route `openai.com` / `chatgpt.com` / `oaistatic.com` / `oaiusercontent.com` to it. Use `--reload` after patch. Re-run when subscription refresh overwrites the yaml. |
| `~/.local/bin/chatgpt0-install` | Installs/refreshes these scripts into `${CC0_BIN_DIR:-~/.local/bin}` (copies, not symlinks — re-run after editing the repo). |

## Install

```bash
chatgpt0-launcher/scripts/chatgpt0-install        # → ~/.local/bin (override with CC0_BIN_DIR)
```

**Prerequisite — the shared gost chain must exist.** chatgpt0 reuses `cc0-gost`; it does not start its
own. From [cc0-claude0-launcher](../cc0-claude0-launcher/SKILL.md):

```bash
cc0-install            # installs cc0-gost, cc0-set-egress, etc.
cc0-set-egress 127.0.0.1:1114 198.51.100.28   # writes ~/.config/cc0/env + refreshes gost + verifies
cc0-gost install       # persistent gost LaunchAgent (11800 → socks5), then CC0_NO_AUTO_GOST=1
```

**Dependencies**: `gost`, `curl`; `ChatGPT.app` (tested with **1.2026.183**).

## Operating

- **Desktop**: **`chatgpt0-here`** — **not** Dock and **not** `open -a ChatGPT` (those use full `~/.codex` + skip proxy argv). Like **`claude0-here`** vs Dock Claude.
- **First login / Google OAuth**: install once with `chatgpt0-oauth-browser-install`, set **System Settings → Desktop & Web Browser → ChatGPT OAuth Browser**, then use `chatgpt0-login-here` and click 登录 / Continue with Google. OAuth URLs open in AdsPower profile `CHATGPT0_ADSPOWER_PROFILE` (default `k1evtocn`) instead of Chrome.
- **Verify**: `chatgpt0-verify-egress`.

```bash
chatgpt0-verify-egress          # SOCKS + gost + chatgpt.com all report CC0_EXPECT_EGRESS_IP
```

## Common env toggles

All egress params (`CC0_SOCKS5`, `CC0_GOST_HTTP_HOST`/`PORT`, `CC0_EXPECT_EGRESS_IP`) live in
`~/.config/cc0/env` and are shared with cc0. ChatGPT-specific toggles:

| Variable | Meaning |
| --- | --- |
| `CHATGPT0_CODEX_HOME` | Isolated Codex home for ChatGPT Desktop (default `~/.config/chatgpt0/codex`). Materialized from `~/.codex/config.toml` with provider stripped. |
| `CHATGPT0_CODEX_SOURCE` | Source config to strip (default `~/.codex/config.toml`). Never modified. |
| `CHATGPT0_CODEX_HOME_RESET=1` | Re-materialize stripped `config.toml` from source (one-shot with `chatgpt0-codex-home-init`). |
| `CHATGPT0_SUPPRESS_STRIP_NOTICE=1` | Hide routine provider-strip notice on launch (set by `chatgpt0`). |
| `CHATGPT0_APP` | Path to `ChatGPT.app` or its inner `…/Contents/MacOS/ChatGPT` (default: `/Applications/ChatGPT.app`). |
| `CHATGPT0_SKIP_EGRESS_CHECK=1` | Skip the ipify egress gate (break-glass only; also honors `CC0_SKIP_EGRESS_CHECK`). |
| `CHATGPT0_GUI_IF_RUNNING` | Desktop: `focus` (default — activate existing ChatGPT when proxy active) \| `restart` (always quit first) \| `fail` (exit 1 if ChatGPT already running). |
| `CHATGPT0_NO_GUI_CHROMIUM_ARGS=1` | Do **not** inject Chromium `--proxy-server`/`--disable-quic`; env proxies only. Bisect app conflicts here. |
| `CHATGPT0_GUI_QUIET_STDERR=1` | Filter harmless ChatGPT stdout/stderr noise (default **1**). Newer builds (26.715+) log heavily before login. Set `0` for full logs while debugging. |
| `CHATGPT0_GUI_SILENT=1` | Drop **all** ChatGPT process output (stdout + stderr). Use when you only want the GUI and zero terminal noise. |
| `CHATGPT0_EGRESS_CHECK_TIMEOUT` | curl timeout (seconds) for the egress probe (default 12). |

## Why HTTP_PROXY and not SOCKS5 directly

Same rationale as [codex0-launcher](../codex0-launcher/SKILL.md): OpenAI clients are unstable when pointed
at SOCKS5 directly but recover with explicit `HTTP_PROXY`/`HTTPS_PROXY` through gost's HTTP listener.
The launchers never export `ALL_PROXY`/`SOCKS_PROXY`.

## Debugging

- **`chatgpt0` refuses to start: "no gost HTTP listener"** — `cc0-gost install` (or `cc0-gost`), then `cc0-gost status`.
- **Egress mismatch** — `chatgpt0-verify-egress`; re-run `cc0-set-egress` if SOCKS upstream or expected IP changed.
- **`CC0_EXPECT_EGRESS_IP is not set`** — Configure via `cc0-set-egress`; break-glass: `CHATGPT0_SKIP_EGRESS_CHECK=1`.
- **ChatGPT GEO / IP still wrong, or launched from Dock** — Quit ChatGPT fully, relaunch with `chatgpt0-here`. Confirm with `chatgpt0-verify-egress` (`--proxy-server`/`--disable-quic` in argv + ESTABLISHED connections to gost).
- **Verify green but account still sees wrong IP** — Check the **chatgpt.com** line in `chatgpt0-verify-egress`. A macOS **system proxy** (ClashX etc.) may override gost for some domains; route `openai.com` / `chatgpt.com` / `oaistatic.com` / `oaiusercontent.com` to the fingerprint SOCKS node:

```bash
chatgpt0-clash-openai-rules --reload   # patches ClashX selectConfigName + reloads
```

Re-run after ClashX subscription refresh overwrites `~/.config/clash/*.yaml`.
- **Second instance / stale session** — `chatgpt0` focuses an existing proxied instance; Dock launches without proxy are quit and relaunched. Override with `CHATGPT0_GUI_IF_RUNNING=restart|fail`.
- **"另一个 Codex 进程 … 正在使用此个人资料"** — Stale Chromium `SingletonLock` under `~/Library/Application Support/Codex/` after a crash or helper orphan. `chatgpt0` clears dead-PID locks and terminates `ChatGPTHelper` orphans on relaunch; force cleanup: `CHATGPT0_GUI_IF_RUNNING=restart chatgpt0-here`.
- **Left corner shows "TokenKey Gateway"** — ChatGPT.app shares Codex config; `chatgpt0-here` sets `CODEX_HOME=~/.config/chatgpt0/codex` instead of `~/.codex`. Quit Dock ChatGPT, relaunch with `chatgpt0-here`, sign in again if prompted. Reset native config: `CHATGPT0_CODEX_HOME_RESET=1 chatgpt0-codex-home-init`.

## Related skills

- [cc0-claude0-launcher](../cc0-claude0-launcher/SKILL.md) — owns `cc0-gost`, `cc0-set-egress`, and `~/.config/cc0/env`.
- [codex0-launcher](../codex0-launcher/SKILL.md) — OpenAI Codex CLI on the same chain.
- [lightsail-fingerprint-proxy](../lightsail-fingerprint-proxy/SKILL.md) — underlying SOCKS/fingerprint egress stack.

Authoritative behavior lives in **`chatgpt0-launcher/scripts/`** — **`Read`** before editing logic.
This SKILL.md is the cross-machine bootstrap and parameter-wiring contract.
