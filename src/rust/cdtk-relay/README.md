# cdtk-relay — Rust TLS-PSK 桥

`tls_psk_proxy.js` 的 Rust 替代品：连接设备的 TLS 1.2 PSK 端口，并在 Unix socket 上暴露本地转发。
**不需要 Node.js**，常驻内存 ~10MB（Node 版 ~650MB），启动毫秒级。

## 用法（与 node 版完全相同）

```sh
cdtk-relay <host> <port> <unix_sock_path>
# PSK 的 hex 从 stdin 第一行读入（不经过 argv）；stdin 关闭即退出
# TLS 握手完成后向 stdout 打印 READY
```

`coredevice_session.get_relay_command()` 会自动优先找 `/usr/local/bin/cdtk-relay`（或 `CDTK_RELAY_BIN`），找不到才回退到 `node tls_psk_proxy.js`。

## 构建

```sh
apk add cargo openssl-dev pkgconf musl-dev
cargo build --release -j 1
install -m 755 target/release/cdtk-relay /usr/local/bin/cdtk-relay
```

- 依赖：`openssl`（系统 libssl/libcrypto）、`libc`
- iSH 上请加 `-j 1`：并行 rustc 会同时载入 144MB LLVM，内存不足会崩
- 产物 ~395KB，strip 后

## 实现要点

- TLS 1.2（强制 min=max=TLS1_2），cipher list 为 PSK-AES128-GCM-SHA256 等 8 个 PSK 套件
- PSK 回调：identity 为空串（null-terminated），psk 从 stdin 读到的 hex 解码
- 先 bind UnixListener 再打印 READY，避免 Node 版里「READY 先于 listen」的竞态
- 单线程 poll 事件循环（非阻塞）+ 双向缓冲；只接受一个客户端
- stdin EOF 线程：父进程退出 → 立即退出

## 实测（iPhone14,7 / iOS 27.2.1 / iSH Alpine 3.21 aarch64）

| 指标 | Node 版 | Rust 版 |
|---|---|---|
| 常驻内存（statm） | ~750MB（iSH 记账） | ~9.7MB |
| 整机 used 内存（含 Python daemon） | 717MB | 66MB |
| 空闲 CPU | 0% | 0% |
| `cdtk-diag perf`（warm） | 0.9–1.1s | 0.85–1.09s |
| `cdtk-install list`（warm） | 2.7–3.2s | 2.7–3.2s |
| `cdtk-daemon` 冷启动首条命令 | ~35s | ~23s |
