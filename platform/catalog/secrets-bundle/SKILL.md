---
name: secrets-bundle
description: >-
  Pack and restore high-value Mac secrets/state across machines (cc-switch.db, CLI auth/config, ssh key, zshrc, Documents/keys) as an encrypted archive with login-keychain passphrase storage. Use for secrets-bundle pack/apply/check/keychain.
---

# secrets-bundle

Encrypts high-value machine-local credentials and configuration into a portable `.tar.gz.enc` bundle for AirDrop / iCloud transfer to another Mac, and restores it cleanly on the target machine.

## Commands

```sh
# Inspect what will be packed and check drift against baseline
python3 scripts/secrets_bundle.py list
python3 scripts/secrets_bundle.py check

# Store / check / delete passphrase in macOS login keychain (never printed)
python3 scripts/secrets_bundle.py keychain set
python3 scripts/secrets_bundle.py keychain status

# Pack encrypted bundle (optional --output / --no-icloud-sync)
scripts/secrets-bundle-pack

# Dry-run or apply bundle on a target Mac
scripts/secrets-bundle-apply --dry-run /path/to/secrets-bundle.tar.gz.enc
scripts/secrets-bundle-apply /path/to/secrets-bundle.tar.gz.enc
```

## Security boundaries

- Passphrases are read from env, macOS login keychain, or interactive prompt — never stored in repo files.
- Persistent LaunchAgent scheduling (`schedule` / `watch` / `daily`) is intentionally excluded from the platform package.
