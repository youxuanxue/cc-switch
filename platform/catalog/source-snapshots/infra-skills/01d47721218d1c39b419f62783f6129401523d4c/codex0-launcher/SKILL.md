---
name: codex0-launcher
description: >-
  Launch Codex CLI through the cc0 fingerprint proxy stack. Use for codex0 egress, local HTTP/SOCKS proxy routing, QUIC bypass, fixed-IP verification, or reproducing the launcher. Desktop GUI → chatgpt0-launcher.
---

# codex0 launcher (CLI only)

Forces the **Codex CLI** through the same fingerprint SOCKS chain that `cc0` / `claude0` use, with a
verified fixed egress IP. Transport/egress only — `~/.codex/config.toml` (TokenKey, etc.) is left as
configured.

**Desktop GUI:** OpenAI merged Codex into **ChatGPT.app** (`com.openai.codex`). There is no separate
`Codex.app` on current installs. Use [chatgpt0-launcher](../chatgpt0-launcher/SKILL.md) (`chatgpt0-here`)
for the Electron app; this skill covers **terminal `codex` only**.

## How this differs from cc0 / chatgpt0

| | `cc0` / `claude0` | `codex0` (CLI) | `chatgpt0-here` (Desktop) |
| --- | --- | --- | --- |
| Layer | egress + auth strip | egress only | egress + provider strip → native ChatGPT OAuth |
| Client | Claude CLI / Claude.app | **`codex` CLI** | **ChatGPT.app** |
| Config | `~/.claude` stripped overlay | full **`~/.codex`** | **`~/.config/chatgpt0/codex`** |

## Traffic shape

```text
codex CLI (Rust/reqwest)
  HTTP_PROXY = http://CC0_GOST_HTTP_HOST:CC0_GOST_HTTP_PORT  (gost)
        ▼
  socks5://CC0_SOCKS5
        ▼
  public IP = CC0_EXPECT_EGRESS_IP
```

## Scripts

| Entry | Role |
| --- | --- |
| `~/.local/bin/codex0` | Codex **CLI** wrapper. Sources `~/.config/cc0/env`, verifies gost + egress, exports `HTTP(S)_PROXY`, unsets `ALL_PROXY`/`SOCKS_PROXY`, `exec`s `codex`. |
| `~/.local/bin/codex0-verify-egress` | SOCKS + gost + inference-path (`chatgpt.com`) egress check for the CLI chain. |
| `~/.local/bin/codex0-install` | Installs scripts to `~/.local/bin`. |

Removed (OpenAI merged desktop into ChatGPT.app): `codex0-here`, `codex0-app`, `codex0-app-here` — use
`codex0` directly (it already sources `~/.config/cc0/env`) and **`chatgpt0-here`** for the GUI.

## Install

```bash
codex0-launcher/scripts/codex0-install
cc0-install && cc0-set-egress … && cc0-gost install   # shared chain — see cc0-claude0-launcher
```

**Codex binary:** `CODEX0_BIN` or `codex` on PATH; bundled CLI also ships inside ChatGPT.app:
`/Applications/ChatGPT.app/Contents/Resources/codex`.

## Operating

```bash
codex0                  # daily CLI entry (sources ~/.config/cc0/env internally)
codex0 --help
codex0-verify-egress    # CLI / shared chain check; desktop → chatgpt0-verify-egress
```

## Common env toggles

| Variable | Meaning |
| --- | --- |
| `CODEX0_BIN` | Codex CLI path (default: `codex` on PATH, else `/opt/homebrew/bin/codex`). |
| `CODEX0_SKIP_EGRESS_CHECK=1` | Skip ipify egress gate (break-glass). |

## Related skills

- [chatgpt0-launcher](../chatgpt0-launcher/SKILL.md) — ChatGPT Desktop (successor to Codex.app).
- [cc0-claude0-launcher](../cc0-claude0-launcher/SKILL.md) — owns `cc0-gost`, `~/.config/cc0/env`.

Authoritative behavior: **`codex0-launcher/scripts/`**.
