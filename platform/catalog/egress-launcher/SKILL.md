---
name: egress-launcher
description: >-
  Unified fixed-egress launcher for AI CLIs and desktop apps (Claude Code, Codex, ChatGPT, Antigravity, Gemini). Use when routing a CLI or macOS app through a verified local SOCKS5/HTTP egress proxy without hardcoding IPs or endpoints.
---

# egress-launcher

Forces a CLI or macOS desktop app through a configured local SOCKS5/HTTP proxy and verifies the expected fixed egress IP before launching. Replaces the five separate `cc0`/`codex0`/`chatgpt0`/`antigravity0`/`gemini0` launcher packages with one parameterized workflow.

## Configuration (machine-local, never committed)

Create `~/.config/egress-launcher/env` (mode `0600`):

```sh
EGRESS_SOCKS5="127.0.0.1:1114"
EGRESS_HTTP_PROXY="http://127.0.0.1:11800"   # optional HTTP-CONNECT shim
EGRESS_EXPECT_IP="198.51.100.10"             # optional fixed egress IP check
```

Or configure via:

```sh
egress-set 127.0.0.1:1114 198.51.100.10
```

## Usage

```sh
# Verify that the proxy reaches the expected egress IP
egress-verify

# Run any CLI through the verified proxy
egress-run -- claude
egress-run -- codex
egress-run -- gemini

# Launch a macOS desktop app through the verified proxy
egress-run --app "Claude"
egress-run --app "Antigravity"
egress-run --app "ChatGPT"
```

## Fail-closed guarantees

- Fails closed if `EGRESS_SOCKS5` is unset or unreachable.
- If `EGRESS_EXPECT_IP` is set, verifies the live egress IP via `curl --socks5-hostname` before starting the target process; refuses to launch on mismatch.
- Sets `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY` (and lowercase equivalents) plus `NO_PROXY=127.0.0.1,localhost` only for the launched child process.
