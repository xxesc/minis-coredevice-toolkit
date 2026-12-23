# CDTK — CoreDevice ToolKit

在 iPhone 单机上用命令行操作 iOS CoreDevice (RSD) 服务——装包、注入触控、读沙盒、管描述文件、看崩溃日志。不连电脑，不越狱。MIT 协议。

**[English](README.md) | 中文**

## 安装

```bash
cd src && sh setup.sh
cdtk-doctor
```

`setup.sh` 在装有 `cargo` 时会编译小巧的 Rust TLS-PSK 桥（`src/rust/cdtk-relay`），否则回退 Node.js 桥接。`cdtk-daemon start` 可常驻复用隧道，后续命令 1–3 秒完成。

## 文档

[配对](references/PAIRING_GUIDE_zh.md) · [回环](references/SURGE_LOOPBACK_zh.md) · [WireGuard 中继](references/WIREGUARD_RELAY_zh.md) · [排障](references/TROUBLESHOOTING_zh.md) · [技能示例](SKILL.example.md) · [5G 保持测试](references/CELLULAR_HOLD_TEST_zh.md)

实测 iPhone 14 / iOS 27.2.1，宿主 Minis 1.16。
