# CDTK — CoreDevice ToolKit

Operate iOS CoreDevice (RSD) services from a shell **on the iPhone itself** — sideload IPAs, inject touches, read app containers, manage profiles, inspect crash logs. No computer, no jailbreak. MIT licensed.

**English | [中文](README_zh.md)**

## Install

```bash
cd rust && sh setup.sh     # Rust (recommended, one ~2 MB binary)
```

```bash
cd src && sh setup.sh      # Python
cdtk-doctor
```

## Docs

[Pairing](references/PAIRING_GUIDE.md) · [Loopback](references/SURGE_LOOPBACK.md) · [WireGuard relay](references/WIREGUARD_RELAY.md) · [Troubleshooting](references/TROUBLESHOOTING.md) · [Rust](rust/README.md) · [Skill example](SKILL.example.md) · [5G hold test](references/CELLULAR_HOLD_TEST_zh.md)

Verified on iPhone 14 / iOS 27.2.1, host Minis 1.16. Rust ≥ 1.88.
