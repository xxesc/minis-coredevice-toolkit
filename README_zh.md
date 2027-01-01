# CDTK — CoreDevice ToolKit

在 iPhone 单机上用命令行操作 iOS CoreDevice (RSD) 服务——装包、注入触控、读沙盒、管描述文件、看崩溃日志。不连电脑，不越狱。MIT 协议。

**[English](README.md) | 中文**

## 安装

```bash
cd src && sh setup.sh
cdtk-doctor
```

`setup.sh` 在装有 `cargo` 时会编译小巧的 Rust TLS-PSK 桥（`src/rust/cdtk-relay`），否则回退 Node.js 桥接。`cdtk-daemon start` 可常驻复用隧道，后续命令 1–3 秒完成。

## 前置条件

- **本地回环**：设备的 RSD 监听端口要通过「反射到本机」的方式访问 `10.7.0.1`。Surge 有现成配置，示例见
  [`surge/local-loopback.sgmodule`](surge/local-loopback.sgmodule)；其他代理需要等价的「本地反射」能力。反射由当前活动的那条
  VPN 隧道提供，不限于 Surge —— 实测（iPhone 14 / iOS 27.2.1）机器上 Surge 只挂着 App 进程、Shadowrocket 的 PacketTunnel
  在跑时，`10.7.0.1:49152` 照样回 `RPPairing`。iOS 同一时刻只允许一条隧道，所以看 `cdtk-ctrl procs` 里哪个
  `PacketTunnel` 在跑就知道是谁在提供反射。
- **Minis 宿主**：在 Minis 的 iSH 里跑，要在「设置 → 电脑 → 对应电脑 → Phone Network」打开手机网络，否则 `10.7.0.1`
  直接 Connection refused，`cdtk-doctor` 第 4 步会空扫 60 秒端口才报错。
- iPhone 开启【开发者模式】，屏幕保持解锁常亮。
- 配对记录放在 `/root/.cdtk/pairing/`（权限 0600）。
- **签名器**（仅 `cdtk-install` 需要）：[`rcodesign`](https://github.com/indygreg/apple-platform-rs/releases)。现在只有它一个
  后端 —— 旧的 zsign 分支已删，因为 Alpine 仓库没有 zsign 包，那条路径永远走不到。

## 工具清单

`cdtk-doctor` · `cdtk-install` · `cdtk-ctrl` · `cdtk-profile` · `cdtk-fs` · `cdtk-diag` · `cdtk-crash` · `cdtk-inspect` ·
`cdtk-springboard` · `cdtk-proc` · `cdtk-daemon`

每条命令 `--help` 自带用法（`cdtk-doctor` 故意没有：任何参数都会直接开跑完整体检）。

不可逆操作（`cdtk-install uninstall`、`cdtk-fs ... rm`、`cdtk-proc signal kill|term`、`cdtk-springboard apply`）默认被拦下，
必须显式设置 `CDTK_CONFIRM=yes` 才执行。

## 文档

[5G 保持测试](references/CELLULAR_HOLD_TEST_zh.md)

实测 iPhone 14 / iOS 27.2.1，宿主 Minis 1.16。
