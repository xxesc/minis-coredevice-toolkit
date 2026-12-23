# CDTK — CoreDevice ToolKit

Operate iOS CoreDevice (RSD) services from a shell **on the iPhone itself** — sideload IPAs, inject touches, read app containers, manage profiles, inspect crash logs. No computer, no jailbreak. MIT licensed.

**English | [中文](README_zh.md)**

## Install

```bash
cd src && sh setup.sh
cdtk-doctor
```

`setup.sh` builds the small Rust TLS-PSK relay (`src/rust/cdtk-relay`) when `cargo` is available; otherwise it falls back to the Node.js bridge. `cdtk-daemon start` keeps the tunnel warm so later commands run in 1–3 s.

## Docs

[Pairing](references/PAIRING_GUIDE.md) · [Loopback](references/SURGE_LOOPBACK.md) · [WireGuard relay](references/WIREGUARD_RELAY.md) · [Troubleshooting](references/TROUBLESHOOTING.md) · [Skill example](SKILL.example.md) · [5G hold test](references/CELLULAR_HOLD_TEST_zh.md)

Verified on iPhone 14 / iOS 27.2.1, host Minis 1.16.
