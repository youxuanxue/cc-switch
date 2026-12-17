#!/usr/bin/env python3
"""Merge airport subscription YAML with custom/overlay.yaml.

Usage:
  merge_clash_config.py              # write merged config
  merge_clash_config.py --check      # verify merged output is up to date
  merge_clash_config.py --bootstrap  # copy latest subscription snapshot to subscription/raw.yaml
"""
from __future__ import annotations

import argparse
import copy
import hashlib
import os
import sys
from pathlib import Path

import yaml

CLASH_DIR = Path(os.environ.get("CLASH_DIR", Path.home() / ".config" / "clash")).expanduser()
OVERLAY_PATH = CLASH_DIR / "custom" / "overlay.yaml"
SUBSCRIPTION_PATH = CLASH_DIR / "subscription" / "raw.yaml"
DEFAULT_SUBSCRIPTION_FALLBACK = CLASH_DIR / "01856687-ed72-4162-b1a1-44c199a00d05.yaml"
EDGE_TROJAN_LOCAL_PATH = CLASH_DIR / "custom" / "edge-trojan.local.yaml"
EDGE_TROJAN_EXAMPLE_PATH = CLASH_DIR / "custom" / "edge-trojan.local.yaml.example"

CUSTOM_GROUP_NAMES = frozenset({"Edge-Fingerprint", "Cursor", "Airport", "GFW-Gate", "Final"})


def load_yaml(path: Path) -> dict:
    with path.open(encoding="utf-8") as fh:
        data = yaml.safe_load(fh)
    if not isinstance(data, dict):
        raise SystemExit(f"expected mapping in {path}")
    return data


def normalize_rule(rule: str) -> str:
    return rule.strip().lstrip("-").strip()


def rule_to_line(rule: str) -> str:
    body = normalize_rule(rule)
    return f"  - {body}"


def parse_rule_target(rule: str) -> str | None:
    parts = [p.strip() for p in normalize_rule(rule).split(",")]
    if len(parts) < 2:
        return None
    if parts[-1] == "no-resolve" and len(parts) >= 3:
        return parts[-2]
    return parts[-1]


def set_rule_target(rule: str, target: str) -> str:
    parts = [p.strip() for p in normalize_rule(rule).split(",")]
    if parts[-1] == "no-resolve" and len(parts) >= 3:
        parts[-2] = target
    elif len(parts) >= 2:
        parts[-1] = target
    return ",".join(parts)


def rule_key(rule: str) -> str:
    """Rule identity without target (for dedup / replace)."""
    parts = [p.strip() for p in normalize_rule(rule).split(",")]
    if parts[-1:] == ["no-resolve"] and len(parts) >= 3:
        return ",".join(parts[:-2] + [parts[-1]])
    if len(parts) >= 2:
        return ",".join(parts[:-1])
    return normalize_rule(rule)


def apply_edge_trojan_passwords(overlay: dict, secrets_path: Path | None = None) -> dict:
    """Inject Trojan passwords from gitignored local file into overlay proxies.

    Committed overlay.yaml must not carry passwords. Missing local file leaves
    proxies without ``password`` (Clash nodes will fail until the file exists).
    """
    out = copy.deepcopy(overlay)
    path = secrets_path or EDGE_TROJAN_LOCAL_PATH
    if not path.exists():
        return out
    secrets = load_yaml(path)
    passwords = secrets.get("passwords") or {}
    if not isinstance(passwords, dict):
        raise SystemExit(f"expected mapping at passwords: in {path}")
    for proxy in out.get("proxies") or []:
        if not isinstance(proxy, dict) or proxy.get("type") != "trojan":
            continue
        name = proxy.get("name")
        if name in passwords and passwords[name]:
            proxy["password"] = passwords[name]
    return out


def merge_config(subscription: dict, overlay: dict) -> dict:
    merged = copy.deepcopy(subscription)

    extra_proxies = overlay.get("proxies") or []
    proxies = merged.get("proxies") or []
    existing_names = {p.get("name") for p in proxies if isinstance(p, dict)}
    for proxy in extra_proxies:
        name = proxy.get("name")
        if name not in existing_names:
            proxies.append(copy.deepcopy(proxy))
            existing_names.add(name)
    merged["proxies"] = proxies

    groups = merged.get("proxy-groups") or []
    prepend = overlay.get("proxy_groups_prepend") or []
    filtered_groups = [
        g for g in groups if isinstance(g, dict) and g.get("name") not in CUSTOM_GROUP_NAMES
    ]
    proxy_index = next(
        (i for i, g in enumerate(filtered_groups) if isinstance(g, dict) and g.get("name") == "Proxy"),
        len(filtered_groups),
    )
    merged["proxy-groups"] = (
        [copy.deepcopy(g) for g in prepend]
        + filtered_groups[:proxy_index]
        + filtered_groups[proxy_index:]
    )

    dns_patch = overlay.get("dns_patch")
    if dns_patch:
        dns = merged.setdefault("dns", {})
        for key, value in dns_patch.items():
            if isinstance(value, dict) and isinstance(dns.get(key), dict):
                dns[key] = {**dns[key], **copy.deepcopy(value)}
            else:
                dns[key] = copy.deepcopy(value)

    dns_domain_append = overlay.get("dns_fallback_filter_domains_append") or []
    if dns_domain_append:
        dns = merged.setdefault("dns", {})
        fb = dns.setdefault("fallback-filter", {})
        existing = list(fb.get("domain") or [])
        seen = set(existing)
        for item in dns_domain_append:
            if item not in seen:
                existing.append(item)
                seen.add(item)
        fb["domain"] = existing

    dns_fake_ip_filter_append = overlay.get("dns_fake_ip_filter_append") or []
    if dns_fake_ip_filter_append:
        dns = merged.setdefault("dns", {})
        existing = list(dns.get("fake-ip-filter") or [])
        seen = set(existing)
        for item in dns_fake_ip_filter_append:
            if item not in seen:
                existing.append(item)
                seen.add(item)
        dns["fake-ip-filter"] = existing

    rules = [normalize_rule(r) for r in (merged.get("rules") or []) if r]
    remove_set = {normalize_rule(r) for r in (overlay.get("rules_remove") or [])}
    remove_prefixes = [normalize_rule(p) for p in (overlay.get("rules_remove_prefixes") or [])]

    def should_remove(rule: str) -> bool:
        if rule in remove_set:
            return True
        return any(rule == prefix or rule.startswith(prefix + ",") for prefix in remove_prefixes)

    rules = [r for r in rules if not should_remove(r)]

    preserve_targets = set(overlay.get("preserve_rule_targets") or [])
    proxy_target = overlay.get("rules_proxy_target") or "GFW-Gate"
    if overlay.get("rules_proxy_to_airport"):
        patched_rules: list[str] = []
        for rule in rules:
            target = parse_rule_target(rule)
            if target == "Proxy" and target not in preserve_targets:
                rule = set_rule_target(rule, proxy_target)
            patched_rules.append(rule)
        rules = patched_rules

    prepend_rules = [normalize_rule(r) for r in (overlay.get("rules_prepend") or [])]
    prepend_keys = {rule_key(r) for r in prepend_rules}
    rules = [r for r in rules if rule_key(r) not in prepend_keys]

    for rule in overlay.get("rules_add") or []:
        norm = normalize_rule(rule)
        if rule_key(norm) not in {rule_key(r) for r in rules}:
            rules.append(norm)

    anchor = overlay.get("rules_insert_after")
    if anchor:
        anchor = normalize_rule(anchor)
        insert_at = next((i + 1 for i, r in enumerate(rules) if r == anchor), 0)
    else:
        insert_at = 0
    for idx, rule in enumerate(prepend_rules):
        rules.insert(insert_at + idx, rule)

    match_rule = normalize_rule(overlay.get("match_rule") or "MATCH,Final")
    rules = [r for r in rules if not r.startswith("MATCH,")]
    rules.append(match_rule)

    merged["rules"] = rules
    return merged


def dump_yaml(data: dict) -> str:
    # Clash accepts standard YAML; keep readable block style for lists.
    return yaml.dump(
        data,
        allow_unicode=True,
        default_flow_style=False,
        sort_keys=False,
        width=120,
    )


def merged_output_name() -> str:
    if not OVERLAY_PATH.exists():
        return "shadowsocks_1856687.yaml"
    overlay = load_yaml(OVERLAY_PATH)
    return overlay.get("output") or "shadowsocks_1856687.yaml"


def output_path(overlay: dict) -> Path:
    name = overlay.get("output") or "shadowsocks_1856687.yaml"
    return CLASH_DIR / name


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def ensure_subscription(path: Path, bootstrap: bool) -> None:
    if path.exists():
        return
    if bootstrap and DEFAULT_SUBSCRIPTION_FALLBACK.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(DEFAULT_SUBSCRIPTION_FALLBACK.read_text(encoding="utf-8"), encoding="utf-8")
        print(f"bootstrapped subscription → {path}")
        return
    raise SystemExit(
        f"missing subscription file: {path}\n"
        f"  ClashX 更新订阅后复制到 subscription/raw.yaml，或运行 --bootstrap"
    )


def _defaults_read(domain: str, key: str) -> str | None:
    """Read a macOS defaults value; return None when missing/unreadable."""
    import subprocess

    try:
        out = subprocess.check_output(
            ["defaults", "read", domain, key],
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return None
    return out or None


def clash_api_endpoint(config_path: Path | None = None) -> tuple[str, str]:
    """Resolve ClashX external API (host:port, secret).

    ClashX owns a dynamic ``apiPort`` / ``api-secret`` in its app defaults; the
    ``external-controller`` field baked into the merged YAML is often stale
    (e.g. ``:9000``) and must not win over the live ClashX listener.
    """
    secret = ""
    controller = "127.0.0.1:9090"

    api_port = _defaults_read("com.west2online.ClashX", "apiPort")
    api_secret = _defaults_read("com.west2online.ClashX", "api-secret")
    if api_port and api_port.isdigit():
        controller = f"127.0.0.1:{api_port}"
        secret = api_secret or ""
        return controller, secret

    if config_path and config_path.exists():
        merged = load_yaml(config_path)
        controller = merged.get("external-controller") or controller
        secret = merged.get("secret") or secret
    return controller, secret


def reload_clash(config_path: Path) -> None:
    """Best-effort PUT /configs?force=true via Clash external API."""
    import json
    import urllib.error
    import urllib.request

    controller, secret = clash_api_endpoint(config_path)
    payload = json.dumps({"path": str(config_path)}).encode("utf-8")
    url = f"http://{controller}/configs?force=true"
    headers = {"Content-Type": "application/json"}
    if secret:
        headers["Authorization"] = f"Bearer {secret}"
    req = urllib.request.Request(url, data=payload, method="PUT", headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            print(f"clash reload: HTTP {resp.status} via {controller}")
    except urllib.error.URLError as exc:
        print(
            f"clash reload skipped ({exc}) via {controller} — "
            "请在 ClashX 菜单 → 配置 → 重新加载",
            file=sys.stderr,
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="Merge Clash subscription + overlay")
    parser.add_argument("--check", action="store_true", help="exit 1 if merged file drifted")
    parser.add_argument("--bootstrap", action="store_true", help="create subscription/raw.yaml from fallback")
    parser.add_argument("--reload", action="store_true", help="PUT /configs after merge")
    parser.add_argument("--print-output", action="store_true", help="print merged config filename")
    args = parser.parse_args()

    if args.print_output:
        print(merged_output_name())
        return 0

    if not OVERLAY_PATH.exists():
        raise SystemExit(f"missing overlay: {OVERLAY_PATH}")

    ensure_subscription(SUBSCRIPTION_PATH, bootstrap=args.bootstrap)
    overlay = apply_edge_trojan_passwords(load_yaml(OVERLAY_PATH))
    if not EDGE_TROJAN_LOCAL_PATH.exists():
        hint = EDGE_TROJAN_EXAMPLE_PATH if EDGE_TROJAN_EXAMPLE_PATH.exists() else "edge-trojan.local.yaml.example"
        print(
            f"WARN: missing {EDGE_TROJAN_LOCAL_PATH} — Trojan proxies have no password; "
            f"copy {hint} → edge-trojan.local.yaml",
            file=sys.stderr,
        )
    subscription = load_yaml(SUBSCRIPTION_PATH)
    merged = merge_config(subscription, overlay)
    out_text = dump_yaml(merged)
    out_path = output_path(overlay)

    if args.check:
        if not out_path.exists():
            print(f"drift: missing {out_path}")
            return 1
        current_hash = sha256_text(out_path.read_text(encoding="utf-8"))
        expected_hash = sha256_text(out_text)
        if current_hash != expected_hash:
            print(f"drift: {out_path} differs from merge output — run merge_clash_config.py")
            return 1
        print(f"ok: {out_path.name} matches overlay merge")
        return 0

    out_path.write_text(out_text, encoding="utf-8")
    print(f"merged → {out_path} ({len(merged.get('rules') or [])} rules)")

    if args.reload:
        reload_clash(out_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
