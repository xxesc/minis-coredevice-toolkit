# CDTK — CoreDevice ToolKit

Operate iOS CoreDevice (RSD) services from a shell **on the iPhone itself** — sideload IPAs, inject touches, read app containers, manage profiles, inspect crash logs. No computer, no jailbreak. MIT licensed.

**English | [中文](README_zh.md)**

## Install

```bash
cd src && sh setup.sh
cdtk-doctor
```

`setup.sh` builds the small Rust TLS-PSK relay (`src/rust/cdtk-relay`) when `cargo` is available; otherwise it falls back to the Node.js bridge. `cdtk-daemon start` keeps the tunnel warm so later commands run in 1–3 s.

## Requirements

- **Loopback**: the device's RSD listener is reached through a local IP reflection to `10.7.0.1`. Surge ships a ready-made
  configuration — see [`surge/local-loopback.sgmodule`](surge/local-loopback.sgmodule). Other proxies need equivalent
  "reflect to self" support. The reflection comes from whichever VPN tunnel is active, not from Surge specifically: on
  iPhone 14 / iOS 27.2.1 with only Surge's app process alive and Shadowrocket's PacketTunnel running, `10.7.0.1:49152`
  still answers `RPPairing`. iOS allows one tunnel at a time, so the `PacketTunnel` process in `cdtk-ctrl procs` tells you
  who is providing it.
- **Minis host**: when running inside Minis' iSH, turn on Phone Network (Settings → Computers → that computer → Phone
  Network). Without it `10.7.0.1` is Connection refused and `cdtk-doctor` step 4 burns its 60 s port scan before failing.
- **Developer Mode** enabled on the iPhone, screen unlocked and awake.
- **Pairing record** in `/root/.cdtk/pairing/` (mode 0600).
- **Signing** (only for `cdtk-install`): [`rcodesign`](https://github.com/indygreg/apple-platform-rs/releases). It is the only
  signing backend — the old zsign path was removed because Alpine has no zsign package, so that branch was unreachable.

## Tools

`cdtk-doctor` · `cdtk-install` · `cdtk-ctrl` · `cdtk-profile` · `cdtk-fs` · `cdtk-diag` · `cdtk-crash` · `cdtk-inspect` ·
`cdtk-springboard` · `cdtk-proc` · `cdtk-daemon`

Each one prints its own usage with `--help` (`cdtk-doctor` has none by design: any argument runs the full check).

Irreversible commands (`cdtk-install uninstall`, `cdtk-fs ... rm`, `cdtk-proc signal kill|term`, `cdtk-springboard apply`)
are refused unless `CDTK_CONFIRM=yes` is set.

## Docs

[5G hold test](references/CELLULAR_HOLD_TEST_zh.md)

Verified on iPhone 14 / iOS 27.2.1, host Minis 1.16.
