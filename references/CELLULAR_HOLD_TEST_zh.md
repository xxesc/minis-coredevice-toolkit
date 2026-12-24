# 5G 下保持 cdtk 会话测试（Wi-Fi 建立 → 切蜂窝后继续用）

## 要验证的说法

> 只要在 Wi-Fi 下连上 10.7.0.1 回环并保持不断，切到 5G（关 Wi-Fi、开蜂窝数据）后连接还能继续用。

已知事实：5G 下 WireGuard 握手正常，但服务器向 49152 发起的**新连接**全部被拒，原因未查。

cdtk 现在自带 `cdtk-daemon`：常驻进程持有**一个** `CoreDeviceSession`，后续 `cdtk-*` 命令经 `/tmp/cdtk-daemon/daemon.sock` 复用它，不再重新握手。所以直接用 daemon 就能测这个说法——不用另写保活程序。

## 前提

- 已按 README 装好（`sh src/setup.sh`），Wi-Fi 下 `cdtk-doctor` 通过、`cdtk-install list` 正常。
- 手机屏幕解锁并保持常亮，iSH 保持前台（测试目的就是"不断开"，锁屏/切后台会挂起进程）。
- 记下环境：设备型号 / iOS 版本 / 代理 App 及版本（含回环配置）/ cdtk commit。

## 测试 A：主测试（切 5G 后能否继续用）

在**手机 iSH** 里、Wi-Fi 在线时：

```sh
cd <仓库目录>
python3 tools/cdtk-hold-test.py
```

脚本会先停掉旧 daemon、重新启动 daemon，并在 Wi-Fi 下做第一条心跳（`cdtk-install list`，只读）。

看到 `READY: 会话已建立（Wi-Fi 下）` 后：

1. 关闭 Wi-Fi，打开蜂窝数据（5G），**不要锁屏、不要切出 iSH**。
2. 观察心跳：每条 `#NNN OK/FAIL` 带时间、耗时和 daemon 的 `session` 状态；失败会打印 stderr 摘要。
3. 连续失败 3 次自动停止；想提前停按 Ctrl+C。日志同时在 `/tmp/cdtk-hold-test.log`。

关键记录：

- 从关 Wi-Fi 到第一条 FAIL（或一直没 FAIL）过了多久、多少条 OK；
- 失败时的报错文字、daemon 的 `session` 是否变成 `no`。

## 测试 B：对照组（5G 下新建会话）

在 5G 下（daemon 已停掉）：

```sh
cdtk-daemon stop
CDTK_DAEMON_AUTOSTART=0 CDTK_RSD_SCAN=0 cdtk-install list
```

预期失败（证明 5G 下**新连接**建不起来）。记录报错。

## 测试 C：什么会打断已经保持的会话

每项单独做，做完回 Wi-Fi 重新跑测试 A 再测下一项：

| 操作 | 现象（成功/失败 + 报错） |
| --- | --- |
| 锁屏 30 秒后解锁，再跑一条命令 | |
| 把 iSH 切到后台 30 秒后切回 | |
| 静置超过 5 分钟（daemon 默认 3600 秒空闲退出，会被杀掉；测试 A 也用 3600 秒） | |
| 开飞行模式再关掉 | |

## 判定

- **A 在 5G 下持续 OK**（比如 2 分钟以上）→ "保持不断就能在 5G 用"成立。下一步才值得讨论常驻/自动恢复；注意 daemon 目前任何一条失败命令都会**丢弃共享会话**（见 `src/cdtk_daemon.py` `_run_tool`），下一条命令会在 5G 下重新握手并失败。
- **A 切网瞬间就 FAIL** → 该说法在对应 iOS 版本上不成立，把报错贴回来。
- **A 短暂 OK 后 FAIL** → 看 C 里是哪一项触发的（锁屏 / 切后台 / 飞行模式）。

## 注意

- 测试期间不要同时跑其它 `cdtk-*` 命令，也不要跑 `cdtk-doctor`（它会另开一条裸 RSD 会话，把 daemon 的隧道顶掉）。
- 测试 A 若在 **Wi-Fi 下**第一条心跳就失败（退出码 3），先 `cdtk-daemon stop && cdtk-doctor` 排查环境，不是本测试要观察的现象。
- 脚本设置了 `CDTK_RSD_PORT=49152`、`CDTK_RSD_SCAN=0`，失败时会快速返回；手动跑测试 B 时也带上，避免扫描 49152–65535 卡几分钟。

## 实测结果（2026-12-24）

环境：iPhone 14 (iPhone14,7) / iOS 27.2.1 (24B156) / Shadowrocket，包含路由 `10.7.0.1/32` / cdtk `f8401e8`（代码 `7897a8c`）。

- **测试 A（主测试）：成立。** 12:21:39 Wi-Fi 下 `READY`（daemon 会话建立）→ 12:22:44 关 Wi-Fi（`en0` 无 IP，`pdp_ip0` 为 `10.92.5.213`，Shadowrocket 的 `utun5` 仍为 `198.18.0.1`）→ 12:22:47–12:31:45 连续 **72 条心跳 OK**（2.4–2.9 秒/条，`session=yes`）。全程 **81 OK / 0 FAIL**，测试结束时 `en0` 仍无 IP。每条心跳就是一次经 daemon 会话的 `cdtk-install list`（rc=0，返回完整应用列表），说明会话活着就能继续用 CDTK 功能。
- **测试 B（对照组）：符合预期。** 5G 下 `CDTK_DAEMON_AUTOSTART=0 CDTK_RSD_SCAN=0 CDTK_RSD_PORT=49152 cdtk-install list` 6 秒失败：`[Errno 111] Connect call failed ('10.7.0.1', 49152)`——5G 下回环不通，**新建**会话建不起来。
- **测试 C：未测**（锁屏 / 切后台 / 静置超 5 分钟 / 飞行模式都会不会打断已保持的会话，还不清楚）。
- **蜂窝网之间切换（5G ↔ 4G）：未实测。** 隧道不经过 Wi-Fi 网卡——它走的是本机内部回环（`10.7.0.1` 经代理 App 的 TUN 反射回手机自己），换 4G/5G 只换外层承载网，只要代理的 VPN 不断，会话应该和 Wi-Fi → 5G 一样保持。可能打断的情况：关闭蜂窝数据 / 开飞行模式会让 VPN 重连（utun 重建）、daemon 自身崩溃等；一旦断了，在蜂窝下建不回来（见测试 B），要回 Wi-Fi 重建。
- 备注：测试结束后约 8 分钟，daemon 进程还在但它的 asyncio transport 报了 `MemoryError`，`cdtk-daemon status` 显示未运行（需要 `cdtk-daemon stop` 后重启）。此时若仍停在 5G，重新建会话会失败（测试 B）。
