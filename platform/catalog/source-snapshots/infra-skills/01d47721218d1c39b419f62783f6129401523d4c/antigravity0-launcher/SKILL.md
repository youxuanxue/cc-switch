---
name: antigravity0-launcher
description: >-
  Launch Google Antigravity CLI and Desktop through the shared cc0 fingerprint proxy stack. Use for agy0/agy0-here, antigravity0-app-here, Antigravity egress, proxy routing, fixed-IP verification, or reproducing the launcher.
---

# agy0 / antigravity0-app launcher (Google Antigravity)

Forces **Google Antigravity CLI and Desktop** traffic through the same fingerprint SOCKS chain that
`cc0` / `claude0` / `codex0` use, with a verified fixed egress IP. This is the **transport/egress**
layer only — auth/state is left exactly as configured.

## How this differs from cc0/claude0 (read first)

| | `cc0` / `claude0` (Anthropic) | `agy0` (Antigravity CLI) | `antigravity0-app` (Antigravity Desktop) |
| --- | --- | --- | --- |
| Layer touched | egress **and** auth (strips `ANTHROPIC_*` to force `/login`) | **egress only** — auth untouched | **egress only** — auth untouched |
| Proxy into client | HTTP_PROXY env (+ Chromium argv for the app) | HTTP_PROXY env (`agy` is a Go CLI, no GUI) | HTTP_PROXY env + Chromium `--proxy-server` / `--disable-quic` |
| Direct SOCKS to client? | n/a | **never** — Go's net/http is more reliable over HTTP CONNECT than direct SOCKS; `ALL_PROXY`/`SOCKS_PROXY` are explicitly unset (same rationale as codex0) | **never** — unset `ALL_PROXY`/`SOCKS_PROXY`; Electron pinned via HTTP CONNECT |
| gost forwarder | own/auto or shared `cc0-gost` | **reuses `cc0-gost`** — does not spawn its own | **reuses `cc0-gost`** |
| Egress params | `~/.config/cc0/env` | **same file** | **same file** |

Because the egress chain is shared, `agy0` reads `CC0_SOCKS5`, `CC0_GOST_HTTP_*`, and
`CC0_EXPECT_EGRESS_IP` straight from `~/.config/cc0/env`. Switch the egress for **all** clients
(Anthropic, Codex, Antigravity) in one step with `cc0-set-egress` (from
[cc0-claude0-launcher](../cc0-claude0-launcher/SKILL.md)).

## Traffic shape

**CLI (`agy0-here`):**

```text
agy --(HTTP_PROXY http://CC0_GOST_HTTP_HOST:PORT, default 127.0.0.1:11800)-->
    cc0-gost (HTTP CONNECT shim) --(-F)--> socks5://CC0_SOCKS5 (ssh -N -D, default 127.0.0.1:1114)
        --> egress CC0_EXPECT_EGRESS_IP   (e.g. 198.51.100.28)
```

**Desktop (`antigravity0-app-here`):**

```text
Antigravity.app --(Chromium --proxy-server=http://127.0.0.1:11800 --disable-quic)-->
    cc0-gost :11800 --> socks5://CC0_SOCKS5 --> CC0_EXPECT_EGRESS_IP
```

OAuth / Cloud Code login webviews must not use macOS system proxy (e.g. ClashX :7890) — launch via
**`antigravity0-app-here`**, not Dock. The launcher also blocks `~/.zshrc` Clash `http_proxy` from
reaching `language_server` (login-shell env resolution) via `ZDOTDIR` + `env -i`.

`agy` is built with Go (go1.27, boringcrypto). Go's `net/http` honors `HTTP_PROXY` / `HTTPS_PROXY` /
`NO_PROXY` for both the login flow (`antigravity-unleash.goog`, Google OAuth,
`cloudcode-pa.googleapis.com`) and every later agent call, so a plain HTTP-CONNECT tunnel covers
**login and real usage** without any TLS interception. Verified two ways:

- a sentinel listener on the HTTP_PROXY port captures `CONNECT antigravity-unleash.goog:443` with
  `User-Agent: Go-http-client/1.1`;
- `agy update` through a dead proxy fails with `proxyconnect tcp: dial tcp …: connection refused`
  (proving it dials **via** the proxy, never direct).

## Files

| Script | Role |
| --- | --- |
| `agy0` | Verify gost is up → measure egress via the proxy and refuse on mismatch with `CC0_EXPECT_EGRESS_IP` → export `HTTP_PROXY/HTTPS_PROXY` (unset `ALL_PROXY/SOCKS_PROXY`) → `exec agy "$@"`. |
| `agy0-here` | Daily CLI entry: source `~/.config/cc0/env`, then run `agy0`. |
| `antigravity0-app` | Desktop analog of `agy0`: verify gost + egress → quit/relaunch or focus existing Antigravity when proxy matches → launch `Antigravity.app` with `--proxy-server` + `--disable-quic`. |
| `antigravity0-app-here` | Daily Desktop entry: source `~/.config/cc0/env`, then run `antigravity0-app`. |
| `antigravity0-install` | Copy the scripts above into `~/.local/bin` (copies, not symlinks; override dir with `CC0_BIN_DIR`). |

## Setup / reproduce on another host

```bash
# 1. egress chain (shared with cc0) — see cc0-claude0-launcher: cc0-install, cc0-gost install,
#    and cc0-set-egress 127.0.0.1:1114 <egress-ip> to write CC0_EXPECT_EGRESS_IP into ~/.config/cc0/env
# 2. the Antigravity CLI binary (optional) and/or Desktop IDE
brew install --cask antigravity-cli      # provides `agy`
brew install --cask antigravity          # provides Antigravity.app
# 3. the launcher scripts
antigravity0-launcher/scripts/antigravity0-install
# 4. first run signs in (OAuth also exits through the fixed IP)
agy0-here                  # CLI
antigravity0-app-here      # Desktop IDE — not Dock
```

## Usage

```bash
# CLI
agy0-here                 # preferred — sources ~/.config/cc0/env first; no args = sign-in flow
agy0-here -p "…"          # args pass straight through to agy (print mode, -c continue, etc.)

# Desktop IDE
antigravity0-app-here     # preferred — OAuth/login via gost, not macOS system proxy (ClashX :7890)
ANTIGRAVITY0_GUI_IF_RUNNING=restart antigravity0-app-here   # force quit + relaunch

# break-glass
AGY0_SKIP_EGRESS_CHECK=1 agy0-here
ANTIGRAVITY0_SKIP_EGRESS_CHECK=1 antigravity0-app-here
AGY0_BIN=/path/to/agy agy0-here
ANTIGRAVITY0_APP=/path/to/Antigravity.app antigravity0-app-here
```

If `agy0` / `antigravity0-app` reports `no gost HTTP listener`, start the shared forwarder with `cc0-gost install`
(from cc0-claude0-launcher) and confirm the SOCKS profile on `CC0_SOCKS5` (port 1114) is up.

**Desktop startup failure via ClashX (:7890):** if Antigravity shows
`oauth2.googleapis.com … connection reset by peer` through `127.0.0.1:7890`, the app was launched
from Dock / system proxy. Quit and use **`antigravity0-app-here`** so OAuth exits via gost `:11800`.

**Desktop OAuth `invalid_grant` on loadCodeAssist:** proxy is already correct but a stale refresh token
remains in Keychain / Electron storage (common after failed logins through the wrong proxy). Run:

```bash
antigravity0-logout
ANTIGRAVITY0_GUI_IF_RUNNING=restart antigravity0-app-here
```

Then sign in again in the app window.
