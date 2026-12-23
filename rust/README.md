# CDTK — Rust 重写版（低内存单二进制）

面向 **iPhone 本机 iSH / Alpine Linux** 的 CDTK（CoreDevice ToolKit）完整 Rust 移植：不再需要 Python、Node.js、`pymobiledevice3`、`pmd-pytcp` 或 `cdtk-relay`，用一个约 2 MB 的 `cdtk` 多调用二进制（busybox 风格）提供原版全部 `cdtk-*` 命令。

> 协议栈与 CLI 语义对齐原 Python 版（`../src/cdtk-*`、`../src/coredevice_session.py`、`../src/cdtk_daemon*.py`）。本仓库构建环境没有连接真机，**协议路径未在真机端到端验证**；安装后请先跑 `cdtk-doctor`。

## 为什么省内存

- **单进程、单二进制**：`cdtk` 通过 `argv[0]`（`cdtk-install` 等符号链接）或 `cdtk <tool>` 分发；无解释器、无 Python 运行时、无 Node 进程、无外部 relay 子进程。
- **编译期瘦身**：`opt-level = "z"`、`lto = true`、`codegen-units = 1`、`panic = "abort"`、`strip = true`；Linux x86_64 release 产物约 **2.1 MB**。
- **精简异步运行时**：tokio 只启用 `current_thread` + `rt/net/io-util/sync/time/fs/macros/io-std` 必要特性，不启用多线程 worker。
- **自带用户态网络栈**：RPPairing pair-verify、TLS 1.2 PSK（OpenSSL）、`smoltcp` IPv6 用户态 TCP、RemoteXPC（HTTP/2 + XPC）与 RSD 全部在进程内完成。TCP 缓冲区默认 RX 128 KB / TX 64 KB，可通过 `CDTK_TCP_RX_BUF` / `CDTK_TCP_TX_BUF` 下调到 8 KB。
- **大文件流式处理**：IPA 安装通过 AFC `/PublicStaging` 分块上传（不整包读入内存）；`fs app push/put` 分块写入并用流式 SHA-256 回读校验；`fs pull` 分块落盘。
- **按需守护进程**：`cdtk-daemon` 可常驻复用隧道；Linux x86_64 release 实测空闲 VmRSS 约 **5.2 MB**（`--help` 进程峰值 RSS 约 17 MB，包含 glibc 下动态 OpenSSL 库映射；iSH/musl 下会不同）。

## 架构

```text
cdtk-* (符号链接/argv[0] 或 cdtk <tool>)
   │  参数解析 · CDTK_CONFIRM 安全闸门 · 可选 daemon 客户端转发
   ▼
配对文件 → RPPairing pair-verify (X25519/Ed25519) → TLS 1.2 PSK
   → smoltcp 用户态 IPv6 TCP (10.7.0.1:<rsd_port>)
   → RemoteXPC (HTTP/2 + XPC) → RSD 握手 (peer_info / 服务端口)
   → lockdown shim / CoreDevice / AFC / HouseArrest / InstallationProxy
     / DVT DTX / WebInspector
```

| 模块 (`cdtk/src/`) | 职责 |
| --- | --- |
| `pairing.rs` | 配对文件查找/解析、host handshake、pair-verify、createListener |
| `tls.rs` `tunnel.rs` `net.rs` | TLS 1.2 PSK、IPv6 隧道、smoltcp 用户态 TCP 与端口发现/扫描 |
| `xpc.rs` `remotexpc.rs` | XPC 值编解码、HTTP/2 framing、RemoteXPC 请求/响应 |
| `service.rs` `rsd.rs` `lock.rs` | RSD 握手与 RSD 服务通道、会话锁、端口探测缓存 |
| `lockdown_services.rs` | RSD lockdown shim 服务封装（诊断、syslog、SpringBoard、崩溃等） |
| `afc.rs` `installation_proxy.rs` | AFC / HouseArrest 文件操作（含流式读写）、InstallationProxy |
| `cored.rs` `webinspector.rs` `dtx.rs` | CoreDevice、WebInspector 协议、DTX/NSKeyedArchiver 客户端 |
| `tools/*.rs` | 11 个 CLI 工具与 daemon 的实现 |
| `main.rs` `lib.rs` | 多调用入口、帮助/版本、guard、daemon 代理、runtime 启动 |

## 构建与安装（iSH / Alpine）

前提：**Rust ≥ 1.88**（由 `plist 1.11` / `tokio 1.55` 的 MSRV 决定）、`openssl-dev`、`pkgconf`、C 工具链（`build-base`）。在 iSH/Alpine 上直接运行：

```bash
cd rust
sh setup.sh
```

脚本行为：

1. 检测到 `apk` 时按需安装缺失的 `cargo`、`openssl-dev`、`pkgconf`、`build-base`；
2. 执行 `cargo build --release -j 1`（单任务编译降低 iSH 构建峰值内存）；
3. 安装 `/usr/local/bin/cdtk`，并注册 11 个兼容符号链接：`cdtk-install`、`cdtk-ctrl`、`cdtk-profile`、`cdtk-fs`、`cdtk-diag`、`cdtk-crash`、`cdtk-inspect`、`cdtk-springboard`、`cdtk-proc`、`cdtk-doctor`、`cdtk-daemon`。

选项与环境变量：

```bash
sh setup.sh --link        # 不复制，直接把 /usr/local/bin/cdtk 链接到构建产物（开发态）
PREFIX=/tmp/cdtk sh setup.sh   # 安装到其它前缀
CARGO_TARGET_DIR=/path sh setup.sh
```

非 Alpine 构建机请自备上述依赖（Debian/Ubuntu 例：`apt install cargo pkg-config libssl-dev build-essential`）。手动构建：

```bash
cargo build --release -j 1
./target/release/cdtk --help
```

## 使用

与原版命令完全同名同参，`cdtk-xxx ...` 与 `cdtk xxx ...` 等价：

```bash
cdtk-doctor                 # 环境体检，中文输出加 --zh
cdtk-install list
cdtk-ctrl procs --apps-only
cdtk-diag battery
cdtk-fs app ls com.example.app
cdtk-inspect list --json
cdtk-daemon start           # 常驻复用隧道；stop / status
```

不可逆操作沿用原版 fail-closed 闸门：`cdtk-install uninstall`、`cdtk-fs app/media rm`、`cdtk-proc signal kill|term`、`cdtk-springboard apply` 在未设置 `CDTK_CONFIRM=yes` 时以 exit 9 拒绝执行（什么都不做）：

```bash
cdtk-install uninstall -y com.example.app          # exit 9
CDTK_CONFIRM=yes cdtk-install uninstall -y com.example.app
```

### 工具对照

| 命令 | 作用 |
| --- | --- |
| `cdtk-install` | 枚举/安装/卸载 IPA（AFC 流式上传；本地重签名可选依赖外部 `zsign`） |
| `cdtk-ctrl` | 拉起 App、进程列表、HID 触控 tap/swipe、hid-list |
| `cdtk-profile` | 描述文件列表/安装/移除（Configuration Profiles） |
| `cdtk-fs` | Media 分区与 App 沙盒（HouseArrest）的 ls/cat/pull/push/put/mkdir/rm |
| `cdtk-diag` | 电池/硬件诊断、性能、syslog 日志 |
| `cdtk-crash` | 崩溃日志 list/view/pull/latest |
| `cdtk-inspect` | WebInspector 页面 list/eval/dump/nav |
| `cdtk-springboard` | 主屏布局 backup/apply |
| `cdtk-proc` | DVT ProcessControl mem/signal |
| `cdtk-doctor` | 双语环境与连通性体检（含真实 pair-verify + createListener） |
| `cdtk-daemon` | 常驻守护进程 start/stop/status/serve，Unix socket 复用隧道 |

## 环境变量

| 类别 | 变量 |
| --- | --- |
| 连接/配对 | `CDTK_PAIRING_FILE` `CDTK_ALLOW_CWD_PAIRING` `CDTK_HOST_UUID` |
| RSD/端口 | `CDTK_RSD_HOST`(10.7.0.1) `CDTK_RSD_PORT`(49152) `CDTK_RSD_PORT_CACHE` `CDTK_RSD_SCAN` `CDTK_RSD_SCAN_RANGE` `CDTK_RSD_SCAN_TIMEOUT` `CDTK_RSD_SCAN_CONCURRENCY` `CDTK_SCAN_BUDGET`(60) `CDTK_HANDSHAKE_TIMEOUT`(10) |
| TCP 缓冲 | `CDTK_TCP_RX_BUF`(128K) `CDTK_TCP_TX_BUF`(64K) |
| 会话锁 | `CDTK_LOCK_FILE` `CDTK_LOCK_TIMEOUT`(120) `CDTK_NO_LOCK` |
| Daemon | `CDTK_NO_DAEMON` `CDTK_DAEMON_AUTOSTART` `CDTK_DAEMON_DIR`(/tmp/cdtk-daemon) `CDTK_DAEMON_IDLE`(300) `CDTK_INSIDE_DAEMON` |
| 确认/签名/调试 | `CDTK_CONFIRM` `CDTK_SIGN_CERT` `CDTK_SIGN_PROV` `CDTK_SIGN_PASS` `CDTK_PROFILE_KEYBAG` `CDTK_DEBUG` |

## 测试

```bash
cd rust
cargo test                 # DTX/NSKeyedArchive 等无设备单测
sh smoke.sh                # 无设备冒烟：帮助/版本/guard/daemon 生命周期与代理往返
```

当前构建环境的结果：`cargo test` 4 项通过；`smoke.sh` 30 项通过；`setup.sh` 在临时 `PREFIX` 下安装与符号链接验证通过。

**未覆盖**：无真机，pair-verify 后的 TLS/用户态 TCP/RSD/服务调用链只做了协议实现交叉核对（DTX 帧与 `pymobiledevice3`/`bpylist2` 对照）与编译验证，未做真机联调。在设备上部署后请以 `cdtk-doctor --zh` 的六步结果为准。

## 与 Python 原版的差异

- 协议栈、配对、隧道、AFC/InstallationProxy/DTX/WebInspector 均在进程内实现，不再生成 `cdtk-relay`/Node 子进程。
- `install` 安装路径统一走 AFC 流式上传 + `PackagePath` 安装；本地 `.ipa` 重签名仍需外部 `zsign`（与原版一致，属可选）。
- `fs app push/put` 改为分块流式写入 + SHA-256 流式回读校验（Python 原版会整文件读入内存）。
- CLI 子命令、输出文案、安全闸门退出码 9、daemon 协议与 socket 权限保持兼容。