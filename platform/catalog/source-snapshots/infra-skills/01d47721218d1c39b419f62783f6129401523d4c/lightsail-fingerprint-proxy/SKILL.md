---
name: lightsail-fingerprint-proxy
description: >-
  Operate the macOS Lightsail fingerprint-egress proxy stack. Use for cc0-gost, SOCKS/HTTP proxy ports, AdsPower failures, egress IP mismatch, broken tunnels, or reproducing the stack.
---

# Lightsail fingerprint-egress proxy stack

End-to-end chain for outbound traffic (Anthropic / OpenAI / Antigravity / AdsPower browser)
with a **stable per-edge egress IP** through AWS Lightsail edges, consumed by `cc0` / `claude0` /
`codex0` / `agy0` and AdsPower fingerprint browsers.

```
AdsPower SunBrowser / cc0 / claude0 / codex0 / agy0
        ↓  (AdsPower: SOCKS 127.0.0.1:<port>; cc0 et al: HTTP 127.0.0.1:11800 → gost)
gost :11800   (HTTP CONNECT → SOCKS; auto-started by cc0 unless CC0_NO_AUTO_GOST=1)
        ↓
SSH dynamic SOCKS 127.0.0.1:<port>   ← lightsail-<edge>-socks (LaunchAgent)
        ↓
Lightsail edge instance (public SSH :22)  → egress IP
```

**Not edge-bound.** This stack runs **one tunnel per edge**; the skill is a pattern, not a single
edge. Add/retire edges by adding/removing a `lightsail-<edge>-socks` script + LaunchAgent pair.

**Not ss-local.** Each local SOCKS port is an **SSH `-D` dynamic forward** refreshed from AWS
Lightsail ephemeral keys — not shadowsocks. (The oh3 tunnel explicitly replaced an older
`ss-local:1114 → public :8443` shadowsocks chain so no SS port is exposed.) Legacy `ss-local`
LaunchAgents may still listen on 1097/1098 (different chains) — ignore them here.

Related skill for generic `cc0` / `claude0` wiring: [cc0-claude0-launcher](../cc0-claude0-launcher/SKILL.md).

## Edge instances (this machine)

| Edge | Lightsail instance | Region | Egress IP | Local SOCKS | Tunnel script / LaunchAgent | Heal |
|------|--------------------|--------|-----------|-------------|-----------------------------|------|
| oh1  | `tokenkey-edge-us-oh1-ls` | `us-east-2` | `198.51.100.66` | `127.0.0.1:1107` | `lightsail-oh1-socks` / `com.lightsail.oh1-socks` | `com.lightsail.oh1-socks-heal` |
| or1  | `tokenkey-edge-us-or1-ls` | `us-west-2` | `198.51.100.217` | `127.0.0.1:1109` | `lightsail-or1-socks` / `com.lightsail.or1-socks` | `com.lightsail.or1-socks-heal` |
| or2  | `tokenkey-edge-us-or2-ls` | `us-west-2` | `198.51.100.103` | `127.0.0.1:1108` | `lightsail-or2-socks` / `com.lightsail.or2-socks` | `com.lightsail.or2-socks-heal` |
| oh3  | `edge-ls-us-oh-3`     | `us-east-2` | `198.51.100.28`  | `127.0.0.1:1114` | `lightsail-oh3-socks` / `com.lightsail.oh3-socks` | `com.lightsail.oh3-socks-heal` |

Shared:

| Parameter | Value |
|-----------|-------|
| gost HTTP (cc0 et al) | `127.0.0.1:11800` |
| AdsPower API / profile host | `127.0.0.1:20725` |
| **Active cc0 chain** | whatever `CC0_SOCKS5` in `~/.config/cc0/env` points at (currently `127.0.0.1:1107` → oh1 `198.51.100.66`) |
| `CC0_EXPECT_EGRESS_IP` | must equal the active chain's egress (currently `198.51.100.66`) |

The active cc0/codex0/agy0 egress is **whichever edge `CC0_SOCKS5` is pinned to**, not a fixed edge.
AdsPower profiles each point at a specific edge's SOCKS port (e.g. profile `k1d7q3m5` → `1114`).
Start URL pattern: `https://start.adspower.net/?id=<profile_id>&host=127.0.0.1:20725`.

## ⚠️ Port-22 trap (most common cause of a sudden break)

These tunnels SSH into the edge on **public port 22**. The sub2api edge firewall hardening
(`deploy/aws/lightsail/provision-edge.sh` and `ops/stage0/verify-edge-lightsail-network.sh
--enforce-ports`) declares the complete port set `443 + 8443` with **`put-instance-public-ports`
(replace semantics)** — which **closes port 22**. So:

- Any `--enforce-ports`, a re-provision, or an "open 8443" rollout that uses `put` with only
  `443/8443` will **drop port 22** on the egress edge and the tunnel dies with
  `ssh: connect to host <ip> port 22: Operation timed out`.
- The egress edges (e.g. oh3) are **dual-purpose**: TokenKey relay (443) **and** fingerprint SSH
  egress (22). They MUST keep 22 open even though the relay hardening wants it closed.
- **Fix / preserve 22** (additive `put` declaring the full desired set):
  ```bash
  aws lightsail put-instance-public-ports --region <region> --instance-name <instance> \
    --port-infos \
      "fromPort=22,toPort=22,protocol=tcp,cidrs=0.0.0.0/0" \
      "fromPort=443,toPort=443,protocol=tcp,cidrs=0.0.0.0/0" \
      "fromPort=8443,toPort=8443,protocol=tcp,cidrs=0.0.0.0/0"
  ```
  (Tighten 22 to your egress `/32` once it's stable; `open-instance-public-ports` is de-authorized
  in the edge OIDC role — use `put` with the full set.)

## What the agent should do first

### Proxy broken / "又坏了"

Identify the active edge from `~/.config/cc0/env` (`CC0_SOCKS5` → local port → edge in the table),
then run checks **in order**; stop at the first failure and fix before continuing. Substitute the
edge's port for `<port>` and its instance/region:

```bash
cat ~/.config/cc0/env                                  # which edge/port is active?
lightsail-<edge>-socks status
nc -z -w 2 127.0.0.1 <port> && echo socks:up || echo socks:down
nc -z -w 2 127.0.0.1 20725 && echo adspower:up || echo adspower:down
# Edge firewall must show 22 open (the trap above):
aws lightsail get-instance-port-states --region <region> --instance-name <instance> \
  --query "portStates[?state=='open'].fromPort" --output text
curl -fsS --max-time 8 --socks5-hostname 127.0.0.1:<port> https://api.ipify.org && echo
curl -fsS --max-time 8 --proxy http://127.0.0.1:11800 https://api.ipify.org && echo
```

| Symptom | Likely cause | Fix |
|---------|--------------|-----|
| `ssh: connect to host <ip> port 22: timed out`; firewall shows only `443 8443` | **Port-22 trap** (edge firewall hardening closed 22) | Reopen 22 with the additive `put` above, then `launchctl kickstart -k gui/$(id -u)/com.lightsail.<edge>-socks` |
| `<port>` down, launchd not loaded | Tunnel not installed/booted out | `lightsail-<edge>-socks install` or `start` |
| `<port>` down, log `Permission denied` | Stale Lightsail SSH key | `launchctl kickstart -k gui/$(id -u)/com.lightsail.<edge>-socks` (refreshes keys on restart) |
| `<port>` up, ipify ≠ edge egress | Wrong upstream / wrong tunnel | Confirm one listener on `<port>`; restart tunnel |
| `<port>` ok, gost 503 / fails | Stale gost pointing at dead SOCKS | `launchctl kickstart -k gui/$(id -u)/com.cc0.gost` or `cc0-gost install`; verify `readTimeout=2h` |
| `cc0` socket closed / API drop mid-turn | gost 15s timeout or idle TCP through proxy | Updated `cc0` + `cc0-gost`; `cc0-gost install`; set `CC0_NO_AUTO_GOST=1` |
| `<port>` ok, AdsPower pages fail | Profile not using that SOCKS port | Restart AdsPower profile; open `https://start.adspower.net/?id=<id>&host=127.0.0.1:20725` |
| Local heal exhausted (3× fail), `LIKELY_REMOTE_VM_HANG` | Remote VM hang | `aws lightsail stop/start` on the edge; see heal log |
| `cc0` egress mismatch | `CC0_EXPECT_EGRESS_IP` drift | Set to measured ipify IP of the active edge in `~/.config/cc0/env` |

**Automated local heal** (LaunchAgent `com.lightsail.<edge>-socks-heal`, every 180s): probes ipify
via SOCKS; on failure kickstarts the tunnel, then `com.cc0.gost` if needed. Does **not** reboot
Lightsail and does **not** touch the firewall (so it cannot recover from the port-22 trap — that's
manual). Log: `/tmp/lightsail-<edge>-socks-heal.log`. Manual: `lightsail-<edge>-socks heal`.

Lightsail **server** is usually fine if SSH `:22` connects; most outages are **local tunnel down**,
**expired temp key**, or the **port-22 trap**.

### New machine bootstrap

1. **Dependencies**: `brew install gost`; AWS CLI configured (`aws lightsail get-instance-access-details` works).
2. **Install tunnel(s) + LaunchAgent(s)** — one per edge:
   ```bash
   install -m 0755 scripts/lightsail-oh3-socks ~/.local/bin/lightsail-oh3-socks
   lightsail-oh3-socks install && lightsail-oh3-socks status   # must print 198.51.100.28
   ```
3. **cc0 env** — create `~/.config/cc0/env`, pinning the active edge:
   ```bash
   export CC0_SOCKS5="127.0.0.1:1114"          # active edge's SOCKS port (oh3)
   export CC0_GOST_HTTP_HOST="${CC0_GOST_HTTP_HOST:-127.0.0.1}"
   export CC0_GOST_HTTP_PORT="${CC0_GOST_HTTP_PORT:-11800}"
   export CC0_EXPECT_EGRESS_IP="198.51.100.28"  # active edge's egress
   export CC0_GOST_READ_TIMEOUT="${CC0_GOST_READ_TIMEOUT:-2h}"
   export CC0_NO_AUTO_GOST=1                    # persistent gost via cc0-gost install
   ```
   (Hard-pin `CC0_SOCKS5` rather than `:-` defaults — stale codex shell-snapshots hard-export
   `127.0.0.1:1097` and would otherwise win.)
4. **cc0 launchers** — install from [cc0-claude0-launcher](../cc0-claude0-launcher/SKILL.md)
   (`cc0`, `claude0`, `cc0-here`, `claude0-here`, `claude3p`, `claude0-verify-egress`).
5. **AdsPower** — each profile's proxy = SOCKS5 `127.0.0.1:<edge port>`; launch via AdsPower UI or
   start link with `host=127.0.0.1:20725`.
6. **Verify full stack**: `claude0-verify-egress` then `cc0-here -p "ping"`.

## `lightsail-<edge>-socks` (tunnel manager)

Canonical script: [scripts/lightsail-oh3-socks](scripts/lightsail-oh3-socks). It is a template with
edge-specific constants (`REGION` / `INSTANCE` / `HOST` / `LOCAL_PORT` / `LABEL` / `KEYDIR`); add a
new edge by copying it and adjusting those constants.
Installed copies live in `~/.local/bin/`.

| Command | Action |
|---------|--------|
| `install` | Tunnel LaunchAgent + heal LaunchAgent |
| `install-heal` | Heal LaunchAgent only (egress probe every 180s) |
| `heal` | One-shot egress probe; kickstart tunnel/gost on failure |
| `start` / `stop` / `restart` | launchd job control (`stop` also kills ssh on the port) |
| `status` | launchd loaded? port + ipify health |
| `run` | Foreground ssh (used by launchd; refreshes keys each run) |
| `uninstall` / `uninstall-heal` | Remove LaunchAgents |

**Heal logs**: `/tmp/lightsail-<edge>-socks-heal.log` — after 3 consecutive failures logs
`LIKELY_REMOTE_VM_HANG` (override via `LIGHTSAIL_HEAL_FAIL_THRESHOLD` / `LIGHTSAIL_HEAL_INTERVAL`).
**Tunnel logs**: `/tmp/lightsail-<edge>-socks.log`.

**Persistence model**: LaunchAgent `RunAtLoad` + `KeepAlive`. Each restart runs `fetch_keys` (AWS
Lightsail API) then `exec ssh -N -D 127.0.0.1:<port>` with `CertificateFile`. Keys written
atomically (`*.new` + `os.replace`) so stale read-only files don't block refresh.

**Env overrides**: `LIGHTSAIL_REGION`, `LIGHTSAIL_INSTANCE`, `LIGHTSAIL_HOST`, `LIGHTSAIL_USER`,
`LIGHTSAIL_SOCKS_PORT`.

## cc0 / claude0 alignment

- `CC0_SOCKS5` = the active edge's SOCKS port (same one its AdsPower profile uses).
- `CC0_EXPECT_EGRESS_IP` must match ipify through gost (the active edge's egress).
- Start Claude (1p + fingerprint) via **`claude0-here`**, not raw Dock `Claude.app`. Use
  **`claude3p`** for 3p gateway (orthogonal — see cc0-claude0-launcher).
- Verify runtime egress: **`claude0-verify-egress`**.
- If an old gost holds 11800 with a dead upstream, kill it before `cc0`: `lsof -iTCP:11800 -sTCP:LISTEN`.

## Architecture notes

- **Why SSH not ss-local**: edges are reached via Lightsail-managed ephemeral SSH credentials;
  dynamic forward avoids maintaining a shadowsocks server and exposing an SS port.
- **Why LaunchAgent**: manual `ssh -D` dies on sleep, key expiry, or network blips; KeepAlive +
  key refresh on each spawn keeps the port up across reboots.
- **gost role**: cc0/codex0/agy0 speak HTTP CONNECT to local gost; gost forwards to the SOCKS port.
  AdsPower talks SOCKS directly.
- **Dual-purpose edges**: the egress edges also serve TokenKey relay on 443. Firewall changes there
  (see the port-22 trap) affect both — never assume an edge is fingerprint-only.

## Debugging checklist

- [ ] `~/.config/cc0/env` → which edge/port is active?
- [ ] Edge firewall shows **22** open (`get-instance-port-states`) — the port-22 trap
- [ ] `lightsail-<edge>-socks status` → ipify = edge egress
- [ ] Only one process on the SOCKS port (`lsof -iTCP:<port> -sTCP:LISTEN`)
- [ ] AdsPower 20725 reachable
- [ ] `claude0-verify-egress` passes (SOCKS + gost + Claude proxy argv when running)
- [ ] Tail `/tmp/lightsail-<edge>-socks.log` if auth or bind errors

Authoritative script behavior: **Read** the `scripts/lightsail-<edge>-socks` template before editing tunnel logic.
