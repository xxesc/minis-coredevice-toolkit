# CDTK — CoreDevice ToolKit

Drive iOS CoreDevice (RSD) services from a shell **on the iPhone itself**: install IPAs, inject touches, read app containers, manage profiles, read crash logs and battery data — no computer, no jailbreak.

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Host: Minis / iSH](https://img.shields.io/badge/Host-Minis%20%2F%20iSH-green.svg)]()

**English | [中文](README_zh.md)**

## Rust rewrite (recommended: low-memory single binary)

`rust/` is a complete Rust rewrite for a memory-constrained iPhone-local iSH environment: no Python, Node.js, `pymobiledevice3`, `pmd-pytcp`, or `cdtk-relay` required. One ~2 MB multi-call binary `cdtk` provides all 11 original `cdtk-*` commands, with in-process RPPairing pair-verify, TLS 1.2 PSK, an smoltcp userspace IPv6 TCP stack, RemoteXPC/RSD, and the daemon (idle daemon VmRSS ~5 MB on Linux x86_64 release).

```bash
cd rust
sh setup.sh
```

The script installs missing Alpine packages (`cargo openssl-dev pkgconf build-base`), runs `cargo build --release -j 1` (opt-level=z + LTO + strip), and installs `/usr/local/bin/cdtk` plus `cdtk-*` symlinks. Requires Rust >= 1.88; see [rust/README.md](rust/README.md) for details.

The original Python instructions below are kept and still work.

## Scope

- No root, no system partitions — only the services RSD exposes.
- Needs one of two ways to bring `10.7.0.1` back to the phone: Surge ≥ 5.23 with the `[IP Rewrite]` action `reflect` ([loopback guide](references/SURGE_LOOPBACK.md)), which Surge's manual marks as removed in iOS 6.2.0+ and Mac 6.13.0+; or Surge's built-in WireGuard with a relay server you run ([WireGuard relay guide](references/WIREGUARD_RELAY.md)).
- Needs a RemotePairing record ([pairing guide](references/PAIRING_GUIDE.md)); one USB plug-in gets `remoted` to advertise the listener.
- Verified on iPhone 14 / iOS 27.2.1, host Minis 1.16. Other versions untested, no CI.

## How it works

`cdtk-*` reads the key from the pairing record → starts a TLS-PSK relay (Rust `cdtk-relay` preferred, Node.js script as fallback) → connects to `10.7.0.1:<rsd_port>` over the `pmd-pytcp` userspace stack → RSD handshake → RemoteXPC calls → tunnel torn down on exit.

```text
Minis (iSH)                   loopback                    iOS kernel
cdtk-* ── coredevice_session ──► 10.7.0.1:49xxx ──► remoted ──► RSD services
        └ TLS-PSK relay (Rust cdtk-relay, Node fallback) + pytcp userspace stack
```

## Install

```bash
git clone https://github.com/xxesc/minis-coredevice-toolkit.git
cd minis-coredevice-toolkit/src
sh setup.sh
```

`setup.sh` installs the dependencies (`pymobiledevice3` with `--no-deps`, skipping the `sslpsk-pmd3` build) and links the commands into `/usr/local/bin`.

Then run the doctor — six checks, and only the last one (a real `createListener` tunnel) proves the path works:

```bash
cdtk-doctor          # --zh for Chinese output
```

## Irreversible actions are gated

These refuse to run unless `CDTK_CONFIRM=yes` is set, i.e. after a human said yes:

```bash
cdtk-install uninstall -y com.example.app          # exit 9, nothing happens
CDTK_CONFIRM=yes cdtk-install uninstall -y com.example.app
```

Gated: `cdtk-install uninstall`, `cdtk-fs app rm` / `media rm`, `cdtk-proc signal kill|term`, `cdtk-springboard apply`. Everything else is untouched. Implemented in `src/cdtk_guard.py`; on Minis the agent asks with a confirmation card first.

## Docs

[Pairing](references/PAIRING_GUIDE.md) · [Loopback](references/SURGE_LOOPBACK.md) · [WireGuard relay](references/WIREGUARD_RELAY.md) · [Troubleshooting](references/TROUBLESHOOTING.md) · [Skill example](SKILL.example.md) · [5G hold test (zh)](references/CELLULAR_HOLD_TEST_zh.md)
