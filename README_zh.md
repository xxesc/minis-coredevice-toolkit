# CDTK — CoreDevice ToolKit

在 iPhone 单机上用命令行操作 iOS CoreDevice（RSD）服务：装包、注入触控、读沙盒、管描述文件、看崩溃日志与电池数据——不连电脑，不越狱。

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Host: Minis / iSH](https://img.shields.io/badge/Host-Minis%20%2F%20iSH-green.svg)]()

**[English](README.md) | 中文**

## Rust 重写版（推荐：低内存单二进制）

`rust/` 是完整的 Rust 重写，面向 iPhone 本机 iSH 的低内存环境：不再依赖 Python、Node.js、`pymobiledevice3`、`pmd-pytcp` 或 `cdtk-relay`，单个约 2 MB 的 `cdtk` 多调用二进制提供原版全部 11 个 `cdtk-*` 命令，进程内自带 RPPairing pair-verify、TLS 1.2 PSK、smoltcp 用户态 IPv6 TCP、RemoteXPC/RSD 与 daemon（Linux x86_64 release 实测 daemon 空闲 VmRSS 约 5 MB）。

```bash
cd rust
sh setup.sh
```

脚本按需 `apk add cargo openssl-dev pkgconf build-base`，执行 `cargo build --release -j 1`（opt-level=z + LTO + strip），并安装 `/usr/local/bin/cdtk` 与 `cdtk-*` 符号链接。需要 Rust ≥ 1.88，详见 [rust/README.md](rust/README.md)。

下文保留原 Python 版说明（仍可使用）。

## 边界

- 不是越狱：没有 root，不动系统分区，只调用 RSD 暴露的服务。
- 需要用下面两种方式之一把 `10.7.0.1` 送回本机：Surge ≥ 5.23 的 `[IP Rewrite]` 动作 `reflect`（[回环指南](references/SURGE_LOOPBACK_zh.md)），Surge 的手册把它标为从 iOS 6.2.0+、Mac 6.13.0+ 起移除；或者用 Surge 内置的 WireGuard，加上自己运行的中继服务器（[WireGuard 中继指南](references/WIREGUARD_RELAY_zh.md)）。
- 需要一份 RemotePairing 配对文件（[配对指南](references/PAIRING_GUIDE_zh.md)）；首次插一次 USB 让 `remoted` 通告 listener。
- 实测环境：iPhone 14 / iOS 27.2.1，宿主 Minis 1.16。其它版本未验证，仓库无 CI。

## 原理

`cdtk-*` 从配对记录取密钥 → 起 TLS-PSK 桥接（优先 Rust 版 `cdtk-relay`，没有则回退 Node.js 脚本） → 在 `pmd-pytcp` 用户态协议栈上连 `10.7.0.1:<rsd_port>` → RSD 握手 → RemoteXPC 调服务 → 命令结束即拆隧道。

```text
Minis (iSH)                   loopback                    iOS kernel
cdtk-* ── coredevice_session ──► 10.7.0.1:49xxx ──► remoted ──► RSD services
        └ TLS-PSK relay (Rust cdtk-relay, Node fallback) + pytcp userspace stack
```

## 安装

```bash
git clone https://github.com/xxesc/minis-coredevice-toolkit.git
cd minis-coredevice-toolkit/src
sh setup.sh
```

`setup.sh` 装依赖（`pymobiledevice3` 走 `--no-deps`，跳过需要编译的 `sslpsk-pmd3`），并把命令软链进 `/usr/local/bin`。

装完先体检——六步里只有最后一步（真建一次 `createListener` 隧道）能证明通道可用：

```bash
cdtk-doctor          # 中文输出加 --zh
```

## 不可逆操作要先确认

以下几项默认**拒绝执行**（exit 9，什么都没做），必须显式写 `CDTK_CONFIRM=yes`，等于人点了头：

```bash
cdtk-install uninstall -y com.example.app          # 被拦截，exit 9
CDTK_CONFIRM=yes cdtk-install uninstall -y com.example.app
```

拦截范围：`cdtk-install uninstall`、`cdtk-fs app rm` / `media rm`、`cdtk-proc signal kill|term`、`cdtk-springboard apply`。其余命令不受影响。闸门在 `src/cdtk_guard.py`；在 Minis 里运行时，agent 会先弹确认卡。

## 文档

[配对](references/PAIRING_GUIDE_zh.md) · [回环](references/SURGE_LOOPBACK_zh.md) · [WireGuard 中继](references/WIREGUARD_RELAY_zh.md) · [排障](references/TROUBLESHOOTING_zh.md) · [技能示例](SKILL.example.md) · [5G 保持测试](references/CELLULAR_HOLD_TEST_zh.md)
