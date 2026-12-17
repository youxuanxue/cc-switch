---
name: lightsail-socks
description: >-
  Parameterized local SOCKS5 dynamic SSH tunnel to an AWS Lightsail edge instance using short-lived Lightsail SSH credentials. Use when starting or troubleshooting a Lightsail SOCKS5 tunnel without hardcoding instance names or IPs.
---

# lightsail-socks

Single parameterized script replacing per-edge copy-pasted Lightsail SOCKS5 launchers. Fetches a short-lived SSH key via `aws lightsail get-instance-access-details` and opens a local `ssh -N -D` dynamic forward.

## Configuration (machine-local, never committed)

Create `~/.config/lightsail-socks/<edge>.env` (mode `0600`):

```sh
LIGHTSAIL_INSTANCE="my-edge-instance"
LIGHTSAIL_REGION="us-east-2"
LIGHTSAIL_LOCAL_PORT="1114"
LIGHTSAIL_EXPECT_IP="198.51.100.10"   # optional verification
```

## Usage

```sh
# Start tunnel for a named edge profile
lightsail-socks --edge oh3

# Or pass parameters directly
lightsail-socks --instance my-edge --region us-east-2 --port 1114
```

## Security notes

- Temporary SSH keys are written inside a `0700` temp directory and removed on exit via `trap`.
- No instance names, AWS regions, or public IP addresses are committed in this skill.
