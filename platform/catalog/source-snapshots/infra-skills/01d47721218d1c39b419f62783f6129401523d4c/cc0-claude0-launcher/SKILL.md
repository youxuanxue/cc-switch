---
name: cc0-claude0-launcher
description: >-
  Launch Claude Code/Desktop through the cc0 fingerprint proxy and optional Claude-3p relay profile. Use for cc0/claude0 setup, egress mismatch, gost/SOCKS, custom-3p relay, or reproducing launchers.
---

# cc0 / claude0 launcher

## Standard terminology — two orthogonal layers

This skill treats **egress** and **auth** as independent dimensions; pick separately.

- **Egress / transport** — where traffic physically exits. Either `gost(HTTP) → SOCKS5(fingerprint browser) → public IP` (this skill's chain, target IP `CC0_EXPECT_EGRESS_IP`), or system-default direct.
- **Auth / endpoint** — credential + API host.
  - **1p / OAuth** — `/login` to `claude.ai` / `api.anthropic.com`; token in macOS Keychain (no file in `CLAUDE_CONFIG_DIR`).
  - **3p / custom gateway** — Anthropic-compatible relay (own base URL + Bearer or `x-api-key` token).

| Client | Auth / endpoint | Egress / transport | Configured via |
| --- | --- | --- | --- |
| `cc0` (Claude Code CLI) | **1p OAuth** — `ANTHROPIC_*` env stripped to force `/login` | fingerprint chain → `CC0_EXPECT_EGRESS_IP` | `cc0` wrapper |
| `claude0` (Claude.app desktop) | **1p OAuth** — same, OAuth in Keychain | fingerprint chain (Chromium `--proxy-server` + `--disable-quic`) | `claude0` wrapper |
| Native `claude` CLI (no wrapper) | **3p** — `~/.claude/settings.json` `env.ANTHROPIC_BASE_URL` + `env.ANTHROPIC_AUTH_TOKEN` (Bearer) | system default (**not** fingerprint chain) | `~/.claude/settings.json` `env` block — out of `cc0` scope |
| Native `Claude.app` (no wrapper) | **3p** — `inferenceProvider=gateway` + base URL + Bearer key | system default (**not** fingerprint chain) | [Desktop 3p gateway via configLibrary](#desktop-3p-gateway-via-configlibrary) |

Combining `claude0` + 3p gateway profile (fingerprint egress AND custom relay at once) is **not validated**: on first 3p detection the app self-re-execs into the `Claude-3p` profile and may drop the Chromium proxy argv that `cc0` injected. If you need both, test before relying.

## What the agent should do first (new machine + `HOST` + `PORT`)

When the user gives a **local proxy** as `HOST` (often `127.0.0.1`) and `PORT`:

1. **Default mapping (stock `cc0`)** — Treat `HOST:PORT` as the **SOCKS5 upstream** that `gost` forwards to (`-F socks5://HOST:PORT`). Set:
   - `CC0_SOCKS5="${HOST}:${PORT}"`
2. **Not SOCKS?** — The canonical `cc0` script spawns `gost` with **SOCKS5** upstream only. If the user has **only an HTTP/HTTPS proxy** on `HOST:PORT`, do not silently pretend it is SOCKS: either enable a **SOCKS listener** on the same client (Clash / v2rayN / sing-box, etc.) and use that port, or change the `gost -F …` line inside their fork of `cc0` (out of band for this skill).
3. **Next** — Install binaries from [Acquire scripts](#acquire-scripts-on-the-new-machine) (`cc0`, `claude0`, `cc0-gost`), apply [Persist proxy on this machine](#persist-proxy-on-this-machine), [Persistent gost (macOS)](#persistent-gost-macos) when daily-driving **`cc0`**, then [Egress calibration](#egress-calibration).

Traffic shape (unchanged): **Claude → HTTP proxy on `CC0_GOST_HTTP_HOST:CC0_GOST_HTTP_PORT` (gost) → `socks5://CC0_SOCKS5` → public IP / Anthropic**.

**Current fingerprint stack (oh3):** see [lightsail-fingerprint-proxy](../lightsail-fingerprint-proxy/SKILL.md) for SSH SOCKS tunnel, LaunchAgent, AdsPower, and `CC0_EXPECT_EGRESS_IP=198.51.100.28`.

**OpenAI on the same chain:** CLI → [codex0-launcher](../codex0-launcher/SKILL.md) (`codex0`). Desktop → [chatgpt0-launcher](../chatgpt0-launcher/SKILL.md) (`chatgpt0-here`) — OpenAI merged Codex into ChatGPT.app; there is no separate `Codex.app`. Both reuse `cc0-gost` and `~/.config/cc0/env`.

**Claude Desktop caveat:** Electron/Chromium does **not** reliably honor `HTTP(S)_PROXY` for every request; QUIC/HTTP3 can bypass an HTTP proxy. Stock **`cc0`** fixes that path by injecting Chromium **`--proxy-server`** pointing at **the same local gost HTTP listener** and **`--disable-quic`** whenever **`CC0_GUI_APP_LAUNCH=1`** (set by **`claude0`**), unless **`CC0_NO_GUI_CHROMIUM_ARGS=1`**. No `--proxy-bypass-list` is injected — Chromium's default still bypasses loopback, so local preview servers (Launch / Artifacts on `localhost:*`) keep working.

## Relationship

| Entry | Role |
| ------ | ------ |
| `~/.local/bin/cc0` | Wraps **`CLAUDE_BIN`** (default `~/.local/bin/claude`): overlay merge, strips `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` / `ANTHROPIC_BASE_URL` from effective JSON, **`env -i`** child with **`HTTP_PROXY` / `HTTPS_PROXY` / `http_proxy` / `https_proxy` / `ALL_PROXY` / `NO_PROXY`** aimed at **local gost**, optional egress check via ipify through that listener. GUI launch adds Chromium argv (see caveat above); CLI uses **`CC0_GUI_APP_LAUNCH`** unset → no Chromium flags. |
| `~/.local/bin/claude0` | Resolves **Claude.app** `Contents/MacOS/Claude`, sets `CLAUDE_BIN`, **`CC0_GUI_APP_LAUNCH=1`**, **`exec $CC0_BIN`** (default `~/.local/bin/cc0`). **macOS desktop only.** |
| `~/.local/bin/cc0-here` | Sources **`~/.config/cc0/env`**, then **`exec cc0`**. Daily CLI entry for login + fingerprint egress. |
| `~/.local/bin/claude0-here` | Sources **`~/.config/cc0/env`**, then **`exec claude0`**. Daily Desktop entry for **1p OAuth + fingerprint egress** — never use Dock for this path. |
| `~/.local/bin/claude3p` | Quits Claude, preflights gateway (`/v1/models` + `/v1/messages` with Desktop Electron UA), pins `deploymentMode=3p`, mirrors **`bypassPermissionsModeEnabled`** from 1p when missing, launches **`open -a Claude`**, polls `ConfigHealth` — **exits 1** on `provider_error` or 1p fallback instead of silently switching modes. |
| `~/.local/bin/claude0-verify-egress` | Mechanical check: ipify via SOCKS + gost, gost process, Claude proxy argv + connections when running. |
| `~/.local/bin/cc0-gost` | Long-lived gost: **`run`** (foreground), **`install`** / **`status`** (macOS LaunchAgent `com.cc0.gost`). Pair with **`CC0_NO_AUTO_GOST=1`** so **`cc0`** never kills shared gost on exit. |
| `~/.local/bin/claude0-fix-shipit` | One-shot: fix the Claude Desktop ShipIt auto-update cache when owned by root (chowns to the current user with sudo). `claude0` preflights this and points here when the cache is unreadable. |
| `~/.local/bin/cc0-set-egress` | One-step egress switch: **`cc0-set-egress <socks_host:port> <expected_egress_ip>`** — upserts `CC0_SOCKS5` + `CC0_EXPECT_EGRESS_IP` into `~/.config/cc0/env`, refreshes `com.cc0.gost`, then runs `claude0-verify-egress`. |
| `~/.local/bin/cc0-install` | Installs/refreshes all launcher scripts from this repo into **`${CC0_BIN_DIR:-~/.local/bin}`** (copies, not symlinks — re-run after editing the repo to avoid drift). |

## Design guarantees

1. **OAuth /login for API routing** — The three keys above never enter the child environment; repo `settings*.json` are not mutated (optional `/tmp` cwd mirror when project JSON contains forbidden keys).
2. **Proxy discipline** — Child env whitelists proxy vars; random `ANTHROPIC_*` or conflicting `*_PROXY` are rejected.
3. **Egress check** — IP observed through the **local HTTP** listener must match `CC0_EXPECT_EGRESS_IP`. There is **no built-in default** (set it via `cc0-set-egress`); `cc0` **refuses to launch** when it is unset rather than silently skipping the gate — explicit `CC0_SKIP_EGRESS_CHECK=1` is the only bypass.
4. **GUI egress parity with gost** — **`claude0`** forces **`CC0_GUI_APP_LAUNCH=1`** so **`cc0`** attaches Chromium **`--proxy-server`** + **`--disable-quic`** to **Claude.app**, aligning desktop session GEO with the SOCKS chain; **`CC0_NO_GUI_CHROMIUM_ARGS=1`** opts out into env-only proxy hints.
5. **Long SSE / agentic turns** — gost listens as **`http://HOST:PORT?readTimeout=2h&keepalive=true`** (gost v3 default **`readTimeout` is 15s**). Child gets **`CLAUDE_CODE_REMOTE_SEND_KEEPALIVES=true`**, **`BUN_CONFIG_HTTP_IDLE_TIMEOUT`**, **`BUN_CONFIG_HTTP_RETRY_COUNT`** (from **`CC0_BUN_*`**).

## Acquire scripts on the new machine

Canonical sources in this repo: **`cc0-claude0-launcher/scripts/`** (`cc0`, `cc0-gost`, `claude0`, `cc0-here`, `claude0-here`, `claude3p`, `claude0-verify-egress`, `claude0-fix-shipit`, `cc0-set-egress`, `cc0-install`).

Install (or re-install after editing the repo — copies, not symlinks) with **`cc0-install`**:

```bash
cc0-claude0-launcher/scripts/cc0-install        # → ~/.local/bin (override with CC0_BIN_DIR)
```

Ensure **`~/.local/bin/claude`** exists for CLI (or set `CLAUDE_BIN` when invoking `cc0`).

**Dependencies**: `brew install gost` (or distro package), `curl`, `python3` on `PATH`.

## Persist proxy on this machine

**Profile file** (recommended): `~/.config/cc0/env` (mode `0600` if it ever held secrets — here it is only host/port/IP):

```bash
# Machine-local: set HOST:PORT to the user's SOCKS5 listener (example port 1097).
export CC0_SOCKS5="${CC0_SOCKS5:-127.0.0.1:1097}"
export CC0_GOST_HTTP_HOST="${CC0_GOST_HTTP_HOST:-127.0.0.1}"
export CC0_GOST_HTTP_PORT="${CC0_GOST_HTTP_PORT:-11800}"
export CC0_GOST_READ_TIMEOUT="${CC0_GOST_READ_TIMEOUT:-2h}"
export CC0_BUN_HTTP_IDLE_TIMEOUT="${CC0_BUN_HTTP_IDLE_TIMEOUT:-600}"
export CC0_BUN_HTTP_RETRY_COUNT="${CC0_BUN_HTTP_RETRY_COUNT:-3}"
# export CC0_SKIP_EGRESS_CHECK=1   # break-glass only (e.g. first dry run without ipify)
#
# Fill after egress calibration (see **Egress calibration**); uncomment before daily use:
# export CC0_EXPECT_EGRESS_IP="203.0.113.42"
# After `cc0-gost install` (macOS LaunchAgent):
# export CC0_NO_AUTO_GOST=1
#
# Claude Desktop (`claude0`): ~/.local/bin/cc0 adds Chromium `--proxy-server`/`--disable-quic`
# targeting these settings. Opt out (bisect / rare app conflict):
# export CC0_NO_GUI_CHROMIUM_ARGS=1   # env proxies only — no Chromium argv
#
# export CC0_USER_OVERLAY="$HOME/.cache/cc0/claude-user-overlay"  # optional override
```

Replace the example IP with your measured egress. Until it is set, use **`CC0_SKIP_EGRESS_CHECK=1`** only for smoke tests — not as a steady state.

**Thin launchers** — install from [Acquire scripts](#acquire-scripts-on-the-new-machine). Use **`cc0-here` / `claude0-here` / `claude3p`** in docs and shell aliases so policy changes live in one file (`~/.config/cc0/env` for the cc0 paths only).

**`claude0` note** — It already `exec`s `CC0_BIN` (default `~/.local/bin/cc0`); exporting `CC0_SOCKS5` before `claude0` is enough. Prefer **`claude0-here`** so `~/.config/cc0/env` is always sourced.

## Egress calibration

With the **SOCKS profile or client running** and either auto-gost or `cc0-gost`:

```bash
# After setting CC0_GOST_HTTP_* to match cc0 (defaults shown):
curl -fsS --proxy "http://${CC0_GOST_HTTP_HOST:-127.0.0.1}:${CC0_GOST_HTTP_PORT:-11800}" https://api.ipify.org && echo
```

Once you know the IP, wire SOCKS + expected egress in one step (writes `~/.config/cc0/env`, refreshes `com.cc0.gost`, verifies) — there is **no built-in default IP**:

```bash
cc0-set-egress 127.0.0.1:<socks_port> <printed_egress_ip>
```

If probing before first `cc0` run, start gost explicitly:

```bash
CC0_SOCKS5=127.0.0.1:<socks_port> CC0_GOST_HTTP_PORT=11800 cc0-gost run &   # then curl as above
```

## Persistent gost (macOS)

On macOS, prefer a LaunchAgent so gost survives **`cc0`** exit, reboot, and long sessions. One listener on **`CC0_GOST_HTTP_PORT`** with **`readTimeout=2h`**.

```bash
# Write ~/.config/cc0/env first (SOCKS + CC0_GOST_*), then install — install reads that file
# and embeds CC0_* into the LaunchAgent plist (re-run install after env changes):
cc0-gost install          # writes ~/Library/LaunchAgents/com.cc0.gost.plist
cc0-gost status           # launchd loaded + port open
```

Then set **`export CC0_NO_AUTO_GOST=1`** in **`~/.config/cc0/env`**. Restart any running **`cc0`** so the child picks up keepalive env.

**Replace stale gost** (old process without `readTimeout=2h` still on 11800):

```bash
lsof -iTCP:11800 -sTCP:LISTEN    # note PID
kill <pid>                       # only if not launchd-managed
launchctl kickstart -k "gui/$(id -u)/com.cc0.gost"
ps aux | rg 'gost -L'            # expect readTimeout=2h&keepalive=true
```

Logs: **`/tmp/cc0-gost.log`** (LaunchAgent), **`~/.claude/debug/gost.log`** (all gost runs appending here when configured).

## Common env toggles

| Variable | Meaning |
| -------- | ------- |
| `CC0_SKIP_EGRESS_CHECK=1` | Skip ipify check (break-glass only). |
| `CC0_NO_AUTO_GOST=1` | Require **`cc0-gost`** already listening (use with **`cc0-gost install`** on macOS). |
| `CC0_GOST_READ_TIMEOUT` | gost HTTP listener `readTimeout` (default **`2h`**). gost v3 default is **15s** and breaks long thinking/SSE. |
| `CC0_BUN_HTTP_IDLE_TIMEOUT` / `CC0_BUN_HTTP_RETRY_COUNT` | **`cc0`** forwards into child as **`BUN_CONFIG_HTTP_IDLE_TIMEOUT`** / **`BUN_CONFIG_HTTP_RETRY_COUNT`** (defaults **600** / **3**). |
| *(injected by `cc0`)* | **`CLAUDE_CODE_REMOTE_SEND_KEEPALIVES=true`** — not user-set; always on in **`cc0`** child. |
| `CC0_CONNECT_IDE=1` | Adds `CLAUDE_CODE_AUTO_CONNECT_IDE=true`. |
| `CC0_GUI_APP_LAUNCH` | Set to **`1`** by **`claude0`** internally; **`cc0`** detects it and passes Chromium **`--proxy-server`** + **`--disable-quic`**. Omit for CLI-only **`cc0`** runs (no Chromium argv). |
| `CC0_NO_GUI_CHROMIUM_ARGS=1` | Do **not** inject Chromium **`--proxy-server`** / **`--disable-quic`** for Claude.app — only **`HTTP*_PROXY` / lowercase `*_proxy`** remain. Bisect conflicts or regressions here. |
| `CC0_CLAUDE_HOME` / `CLAUDE_CONFIG_DIR` | Read-only merge source (see script header). |
| `CC0_GUI_IF_RUNNING` | Desktop only (`claude0`): **`focus`** (default) — activate existing Claude when cc0 proxy is active; quit + relaunch when proxy missing. **`restart`** — always quit first. **`fail`** — exit **1** if Claude is already running (with or without cc0 proxy). |
| `CC0_SUPPRESS_STRIP_NOTICE` | Set by **`claude0`**; hides routine OAuth strip notices on Desktop launch. |
| `CC0_BIN` | Used by **`claude0`** only — path to **`cc0`**, not Claude.app. |

## Operating

- **CLI (1p + fingerprint)**: `cc0-here` or `cc0` (after exporting env). After proxy fixes, **restart** active **`cc0`** sessions so keepalive env applies.
- **macOS GUI (1p + fingerprint)**: `claude0-here` — **not** Dock, **not** `open -a Claude`. If Claude is already running with cc0 proxy, **`claude0` focuses the window** instead of spawning a second instance (avoids IndexedDB `LOCK` errors).
- **macOS GUI (3p gateway)**: `claude3p` after [Desktop 3p gateway via configLibrary](#desktop-3p-gateway-via-configlibrary) is installed under **`Claude-3p/`**. The launcher preflights the relay and refuses to start if `/v1/messages` fails (common cause: API key group has `claude_code_only` — Desktop 3p is not Claude Code).
- **macOS gost daemon**: `cc0-gost install` once; then **`CC0_NO_AUTO_GOST=1`** in env.
- **Linux / headless**: use **`cc0`** + **`CLAUDE_BIN`** pointing at Claude Code CLI; **`claude0`** is irrelevant.
- **Verify egress**: `claude0-verify-egress` — see [Verify egress through SOCKS chain](#verify-egress-through-socks-chain).

## Daily operating — login + fingerprint egress (1p)

Typical oh3 stack (`CC0_SOCKS5=127.0.0.1:1114`, `CC0_EXPECT_EGRESS_IP=198.51.100.28`):

1. Confirm tunnel + chain: `lightsail-oh3-socks status` (or your SOCKS client) and `claude0-verify-egress`.
2. **Quit** any running Claude (Dock sessions bypass proxy).
3. **`claude0-here`** → Sign in to **claude.ai** when prompted (OAuth → Keychain).
4. Optional account-side check: claude.ai → Settings → **Active sessions** → new session GEO matches UK egress.

Traffic shape:

```text
Claude.app → Chromium --proxy-server=http://127.0.0.1:11800 --disable-quic
          → gost :11800 → SOCKS 127.0.0.1:1114 → 198.51.100.28 → api.anthropic.com
```

**Launch gate:** if ipify through gost ≠ `CC0_EXPECT_EGRESS_IP`, **`cc0` refuses to start Claude** — a successful `claude0-here` launch already proves chain-level egress at boot.

## Coexisting 1p login and 3p gateway

Both profiles can live on disk at once. Isolation is by **data dir + launcher**, not by deleting one mode.

| | **1p login + fingerprint** | **3p gateway** |
| --- | --- | --- |
| Data dir | `~/Library/Application Support/Claude/` | `~/Library/Application Support/Claude-3p/` |
| 3p configLibrary | **must not exist** here | **only** here |
| Logs | `~/Library/Logs/Claude/` | `~/Library/Logs/Claude-3p/` |
| Desktop launcher | **`claude0-here`** | **`claude3p`** |
| CLI launcher | **`cc0-here`** | native **`claude`** (`~/.claude/settings.json` 3p `env`) |
| Egress | gost → SOCKS → `CC0_EXPECT_EGRESS_IP` | system default |
| Cowork / Code **Bypass Permissions** | `Claude/claude_desktop_config.json` → `preferences.bypassPermissionsModeEnabled` | **separate** `Claude-3p/claude_desktop_config.json` — **`claude3p` mirrors from 1p** when 3p lacks the flag |

**Desktop:** one `Claude.app` instance at a time — **Quit**, then switch launcher. **CLI:** `cc0-here` and native `claude` can run in parallel terminals.

**Do not:** use **`claude0`** for 3p; put **`configLibrary`** under **`Claude/`**; open login mode from **Dock** (skips the fingerprint SOCKS).

For 3p-only daily use, add `"disableDeploymentModeChooser": true` to the gateway entry JSON so launches skip the Sign-in / Gateway chooser.

### Bypass Permissions in 3p profile

1p and 3p **do not share** Cowork / embedded Claude Code permission prefs. Symptom after switching to **`claude3p`**:

```text
Bypass Permissions mode isn't enabled. The session started in Accept Edits …
```

Settings UI in the 3p profile may write **per-folder** acks (`epitaxy-perm-mode-acks.*`, `bypassPermissionsOptInByAccount`) **without** the global switch Desktop needs to pass **`--dangerously-skip-permissions`** to embedded Claude Code. Log markers in **`~/Library/Logs/Claude-3p/main.log`**:

```text
[CCD] Downgrading session … bypassPermissions → acceptEdits — bypassPermissionsModeEnabled pref is off
[CCD] Failed to set permission mode … session was not launched with --dangerously-skip-permissions
```

**Automatic (stock `claude3p`):** on each launch, if 1p has `preferences.bypassPermissionsModeEnabled: true` and 3p does not, **`claude3p` copies the flag** into `Claude-3p/claude_desktop_config.json`.

**Manual fix** (Quit Claude first):

```bash
python3 <<'PY'
import json, tempfile, os
from pathlib import Path

p = Path.home() / "Library/Application Support/Claude-3p/claude_desktop_config.json"
cfg = json.loads(p.read_text())
cfg.setdefault("preferences", {})["bypassPermissionsModeEnabled"] = True
fd, tmp = tempfile.mkstemp(dir=p.parent, suffix=".json")
os.close(fd)
Path(tmp).write_text(json.dumps(cfg, indent=2) + "\n")
os.replace(tmp, p)
print("ok")
PY
claude3p
```

**After enabling the global flag, start a new Code/Cowork session** — sessions already launched as Accept Edits cannot be upgraded to Bypass in place. Per-project folder bypass maps (`epitaxy-folder-permission-mode.*`) from 1p are also **not** copied; re-ack in 3p or set under `Claude-3p/…/epitaxyPrefs` if needed.

## Verify egress through SOCKS chain

Run **`claude0-verify-egress`** (sources `~/.config/cc0/env`). Layers:

| Layer | What it proves |
| --- | --- |
| ipify via SOCKS | Upstream SOCKS (e.g. 1114) exits at `CC0_EXPECT_EGRESS_IP` |
| ipify via gost | Same IP through the HTTP listener **`cc0` uses** |
| gost process | Listener on `CC0_GOST_HTTP_PORT` forwards to `socks5://CC0_SOCKS5` |
| Claude argv (when running) | `--proxy-server=http://…:11800` and `--disable-quic` present |
| Claude → gost connections | `lsof -iTCP:11800 -sTCP:ESTABLISHED` shows Claude |
| `~/Library/Logs/Claude/main.log` | `[CCD] Resolved system proxy … http://127.0.0.1:11800`; oauth + `api.anthropic.com`; **no** `[custom-3p]` |

Manual one-liners while Claude is running:

```bash
ps -p "$(pgrep -x Claude | head -1)" -ww -o command= | tr ' ' '\n' | rg 'proxy|quic'
lsof -iTCP:11800 -sTCP:ESTABLISHED | rg Claude
grep -E "Resolved system proxy|oauth|custom-3p" ~/Library/Logs/Claude/main.log | tail -5
```

**Misleading signals:** old Active sessions showing pre-proxy GEO — terminate stale sessions in claude.ai and relaunch via **`claude0-here`**. Dock launch with no Chromium proxy argv = not on fingerprint chain.

## Switching from 3p back to login (keep both profiles)

To use login again **without** removing 3p for later:

1. Quit Claude.
2. **`claude0-here`** (do **not** use `claude3p` or Dock).
3. Verify: `claude0-verify-egress` + log markers above.

To **remove 3p entirely** (1p profile untouched):

```bash
osascript -e 'tell application "Claude" to quit' 2>/dev/null || true
for _ in $(seq 1 20); do pgrep -x Claude >/dev/null || break; sleep 1; done
rm -rf ~/Library/Application\ Support/Claude-3p ~/Library/Logs/Claude-3p
claude0-here
```

Optional backup before `rm -rf`: `tar -czf ~/Desktop/claude-3p-backup.tgz -C "$HOME/Library/Application Support" Claude-3p`.

## Desktop 3p gateway via configLibrary

Point **native `Claude.app`** at an Anthropic-compatible relay (own base URL + Bearer token) without `claude0`. This is the desktop equivalent of the CLI's `~/.claude/settings.json` `env.ANTHROPIC_BASE_URL` + `env.ANTHROPIC_AUTH_TOKEN` — but `Claude.app` does **not** read that file; it has its own enterprise `custom-3p` provider with config in a local config library. Use this when you want the desktop chat itself to talk to a relay (token), not just `claude.ai` (OAuth).

### What you get

- `open -a Claude` → desktop chat routes inference (`/v1/messages`) and model discovery (`/v1/models`) to your relay using the Bearer token.
- The app self-re-execs into a **separate `Claude-3p` profile** on first 3p detection: distinct data dir, sessions, history; **logged out of `claude.ai`** (independent of the 1p `Claude` profile).
- Egress stays system-default — orthogonal to `cc0`'s fingerprint chain. See the not-validated note in [Standard terminology](#standard-terminology--two-orthogonal-layers).

### Path gotcha (read first)

The 3p config is read from a **sibling user-data dir with a literal `-3p` suffix**:

```
~/Library/Application Support/Claude-3p/configLibrary/
```

NOT `~/Library/Application Support/Claude/configLibrary/`. Internally Electron's userData is `…/Claude`; the 3p loader (`k8e()`) appends `-3p`. Writing to the wrong dir silently `ENOENT`s in `PCi()` and falls back to 1p OAuth **with no error log**. Symptom: `~/Library/Logs/Claude/main.log` keeps showing `apiHost: 'https://api.anthropic.com'` and `[oauth] looking up token`.

### Pre-check the relay is Anthropic-compatible

```bash
BASE_URL="https://<your-relay-host>"
TOKEN="<your-bearer-token>"
H_AUTH="Authorization: Bearer $TOKEN"
H_VER="anthropic-version: 2023-06-01"

MODELS=$(curl -fsS -H "$H_AUTH" -H "$H_VER" "$BASE_URL/v1/models") && echo "/v1/models OK"
MODEL=$(printf '%s' "$MODELS" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"][0]["id"])')

BODY=$(printf '{"model":"%s","max_tokens":4,"messages":[{"role":"user","content":"ok"}]}' "$MODEL")
curl -fsS -H "$H_AUTH" -H "$H_VER" -H "content-type: application/json" \
  -d "$BODY" "$BASE_URL/v1/messages" >/dev/null \
  && echo "/v1/messages OK ($MODEL)"
```

Both must return 200. The relay must implement `/v1/models` (startup model discovery, blocks 3p activation if it fails) and `/v1/messages` (inference). `bearer` and `x-api-key` both work against Anthropic-compatible relays.

### Install

Idempotent: on re-run, the existing `appliedId` is reused so the same entry file is overwritten — no orphans, no manual cleanup. First run generates a fresh lowercase UUID.

```bash
BASE_URL="https://<your-relay-host>"
TOKEN="<your-bearer-token>"
AUTH_SCHEME="bearer"   # or "x-api-key"
DIR="$HOME/Library/Application Support/Claude-3p/configLibrary"

mkdir -p "$DIR"
UID36=""
[[ -f "$DIR/_meta.json" ]] && UID36=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("appliedId",""))' "$DIR/_meta.json")
[[ "$UID36" =~ ^[a-f0-9-]{36}$ ]] || UID36=$(uuidgen | tr 'A-F' 'a-f')   # must match /^[a-f0-9-]{36}$/, lowercase

cat > "$DIR/_meta.json" <<EOF
{
  "appliedId": "$UID36",
  "entries": [{"id": "$UID36", "name": "gateway"}],
  "isManaged": false,
  "platform": "darwin"
}
EOF

umask 077
cat > "$DIR/$UID36.json" <<EOF
{
  "inferenceProvider": "gateway",
  "inferenceGatewayBaseUrl": "$BASE_URL",
  "inferenceGatewayApiKey": "$TOKEN",
  "inferenceGatewayAuthScheme": "$AUTH_SCHEME",
  "inferenceCredentialKind": "static",
  "disableDeploymentModeChooser": true
}
EOF
chmod 600 "$DIR/$UID36.json"
```

To **skip the deployment-mode chooser** on first launch (auto-enter 3p; hides the `claude.ai` sign-in entry): `"disableDeploymentModeChooser": true` is included in the install template above. `claude3p` also adds it automatically if missing. Otherwise the first launch shows a one-time chooser ("How do you want to use Claude?" → **Continue with Gateway** / Sign in to Claude.ai); the choice persists as `deploymentMode=3p` in `Claude-3p/claude_desktop_config.json`.

### Activate and verify

```bash
claude3p
grep -E "custom-3p|3P mode active|Model discovery|ConfigHealth|Invalid custom3p" \
  ~/Library/Logs/Claude-3p/main.log | tail -10
```

`claude3p` runs the same relay preflight before launch and polls for `ConfigHealth` healthy; on failure it exits before Claude can persist `deploymentMode=1p`.

Expected markers in `~/Library/Logs/Claude-3p/main.log`:

```
[custom-3p] Credentials loaded from enterprise config { provider: 'gateway', ... }
[custom-3p] 3P mode active { provider: 'gateway' }
[custom-3p] Model discovery: <N> found in <ms>ms
[custom-3p] ConfigHealth recomputed { state: 'healthy', provider: 'gateway' }
```

Markers absent + `~/Library/Logs/Claude/main.log` still showing OAuth = wrote to wrong dir (see path gotcha) or relay unreachable.

### Revert to 1p login (see also [Switching from 3p back to login](#switching-from-3p-back-to-login-keep-both-profiles))

**Coexist:** keep `Claude-3p/` on disk; launch login with **`claude0-here`**.

**Remove 3p only** (`Claude/` profile untouched):

```bash
osascript -e 'tell application "Claude" to quit' 2>/dev/null || true
for _ in $(seq 1 20); do pgrep -x Claude >/dev/null || break; sleep 1; done
rm -rf ~/Library/Application\ Support/Claude-3p ~/Library/Logs/Claude-3p
claude0-here
```

### Quick re-verify (wire into shell startup to catch upgrade-induced silent fallback)

Drop this into `~/.zshrc` (or `~/.bashrc`) so an upgrade that silently breaks 3p surfaces on the next prompt instead of relying on memory:

```bash
claude0_3p_verify() {
  local L="$HOME/Library/Logs/Claude-3p/main.log"
  grep -q "ConfigHealth recomputed.*'healthy'.*'gateway'" "$L" 2>/dev/null \
    && echo "claude0-3p: gateway OK" \
    || { echo "claude0-3p: NO healthy gateway marker in $L"; return 1; }
}
# optional: auto-run on each shell prompt
# precmd_functions+=(claude0_3p_verify)   # zsh
```

### Caveats

- **Undocumented enterprise feature.** Keys (`inferenceProvider`, `inferenceGateway*`), enum values (`gateway`/`bearer`/`static`), file layout (`configLibrary/_meta.json` + `<uuid>.json`), and the `userData + "-3p"` suffix are all internal to the Claude.app build and may rename without notice. Use `claude0_3p_verify` above so a silent 1p fallback after an upgrade is caught immediately.
- **Token is plaintext** in `<uuid>.json` (file mode 600). Treat that file as a secret.
- **The `Claude-3p` profile is independent** — separate chat history, sessions, MCP servers, Claude Code install. `claude.ai` chats live in the `Claude` profile and are not visible from `Claude-3p`.
- The schema also supports providers `anthropic`, `vertex`, `bedrock`, `foundry` and a remote `bootstrapUrl` + OIDC enrolment flow; this skill documents only `gateway`. Auth scheme `sso` requires `inferenceGatewayOidc` (interactive OIDC) and is out of scope.

## Debugging

- **`API Error: The socket connection was closed unexpectedly`** — Usually long agentic turns over **gost→SOCKS→SSH**: idle HTTP/2 connections die (~500s) or gost’s default **15s** `readTimeout` fires during extended thinking. **`cc0`** now sets gost `readTimeout=2h`, `CLAUDE_CODE_REMOTE_SEND_KEEPALIVES=true`, and Bun idle/retry env. Also run **`cc0-gost install`** + **`CC0_NO_AUTO_GOST=1`** so exiting one **`cc0`** does not kill shared gost. Confirm with `cc0-gost status` and `tail ~/.claude/debug/gost.log` around the failure time.
- **SOCKS unreachable** — Start the local client/profile; verify `nc -z HOST PORT` (or `curl --socks5 …`).
- **`gost` exits** — `~/.claude/debug/gost.log`; port **`CC0_GOST_HTTP_PORT`** may be busy — pick another and export consistently.
- **Egress mismatch** — Re-run calibration; VPN/profile changes shift the exit IP.
- **ipify/`curl --proxy …` OK but Claude Desktop Active sessions GEO wrong / launch from Dock bypasses proxy** — Run **`claude0-here`**, fully quit Claude first — not raw **Claude.app** without **`cc0`**; run **`claude0-verify-egress`**; **`CC0_NO_GUI_CHROMIUM_ARGS`** disables the Chromium-argv fix on purpose only while troubleshooting.
- **Stale session GEO after fixing proxy** — Terminate **old Desktop sessions** in the Anthropic account UI — new registrations pick up egress after token refresh once Chromium flags apply.
- **Desktop chat still on `api.anthropic.com` after writing configLibrary** — Wrong dir: must be `~/Library/Application Support/Claude-3p/configLibrary/` (literal `-3p` suffix), not `Claude/configLibrary/`. `PCi()` swallows `ENOENT` silently — there is no error log. See [Desktop 3p gateway → Path gotcha](#path-gotcha-read-first).
- **`claude3p` exits before Claude opens / ConfigHealth `provider_error`** — Relay preflight failed. `/v1/models` alone is not enough; Desktop health probes `/v1/messages`. Preflight must send **Desktop Electron User-Agent** (stock `claude3p` sets `CLAUDE3P_DESKTOP_UA`; override via env). If the error mentions Claude Code clients, the API key's group has `claude_code_only` — relay must recognize Desktop 3p UA (sub2api PR #447+) or use an unrestricted group.
- **3p Cowork stuck in Accept Edits / “enable Bypass Permissions in Settings”** — 3p profile missing `preferences.bypassPermissionsModeEnabled` even when Settings show folder-level bypass acks. See [Bypass Permissions in 3p profile](#bypass-permissions-in-3p-profile); re-run **`claude3p`** (mirrors from 1p) or apply the manual JSON fix; then **new session** (old sessions lack `--dangerously-skip-permissions`).
- **Claude silently fell back to 1p after a previous failed 3p launch** — `claude_desktop_config.json` may have `deploymentMode: "1p"`. Re-run `claude3p` (it resets to `3p` before launch) after fixing the relay.
- **IndexedDB `LOCK: File currently in use` on `claude0-here`** — Second Claude instance while one is already open. Fixed in stock **`claude0`**: focuses existing window when `--proxy-server` matches gost; quits and relaunches when Dock instance has no proxy. Override with **`CC0_GUI_IF_RUNNING=restart|fail`**.
- **Harmless Desktop noise (ignore)** — `MaxListenersExceededWarning`, `DEP0169 url.parse`, `BuddyBleTransport reportState`, IMK/input-method lines: upstream Claude.app/Electron, not cc0 egress/auth failures.

Authoritative behavior: **`cc0-claude0-launcher/scripts/`** (`cc0`, `cc0-gost`, `claude0`, `cc0-here`, `claude0-here`, `claude3p`, `claude0-verify-egress`) — **`Read`** before editing logic. This skill is the cross-machine bootstrap and **parameter wiring** contract.
