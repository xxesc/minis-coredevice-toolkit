# 用 Surge 内置 WireGuard 和中继服务器打通 CDTK 回环

**中文 | [English](WIREGUARD_RELAY.md)**

Surge 的手册把 `[IP Rewrite]` 的 `reflect` 动作标为从 iOS 6.2.0+、Mac 6.13.0+ 起移除（见 [Surge 回环配置](SURGE_LOOPBACK_zh.md)）。这条路线不使用 `reflect`：手机上仍然只开 Surge，由 Surge 内置的 WireGuard 把发往 `10.7.0.1` 的连接送到一台自己管理的中继服务器，服务器再把连接送回手机上的 iOS `remoted`。手机上不需要另装 WireGuard App。

这条路线在一台 iPhone 14（iOS 27.2.1）上，用自报版本为 6.100.0（4056）的 Surge 验证通过。其他机型、系统版本和 Surge 版本没有测过。

## 工作方式

```
cdtk-* ──► 10.7.0.1:49152
             │  Surge 会话 A（self-ip 10.77.0.2）
             ▼
      中继服务器上的 cdtk-rsd-relay，监听 10.7.0.1 的 49152 和 62078–65535
             │  每条连接转发到手机的同一端口
             ▼
      Surge 会话 B（self-ip 10.77.0.3，peer-passthrough-ports 放行相同端口）
             │  交给 iOS 系统网络栈
             ▼
      iOS remoted 在 49152 上应答
```

- 49152 是 `remoted` 的 RPPairing 监听端口。
- 62078–65535 是 RSD 运行时分配的监听端口，`cdtk-install` 等命令会用到，所以中继要覆盖这一段。

## 需要准备

- 一台可以用 root 登录的 Linux 服务器，装有 WireGuard 工具（`wg`、`wg-quick`）和 nftables。
- 手机能连到服务器的 UDP 51820。如果服务器的防火墙或安全组不放行新的端口，可以让 WireGuard 握手经过同一台服务器上已有的代理策略：在两条 WireGuard 策略行上加 `underlying-proxy=<该策略>`，并把 `endpoint` 改成服务器上该代理监听的地址。
- 手机上的 Surge 已打开。

## 配置步骤

1. 生成密钥。服务器、客户端会话、透传会话各一对密钥，透传会话另加一个预共享密钥：

   ```sh
   wg genkey | tee server.key | wg pubkey > server.pub
   wg genkey | tee client.key | wg pubkey > client.pub
   wg genkey | tee passthrough.key | wg pubkey > passthrough.pub
   wg genpsk > passthrough.psk
   ```

2. 配置服务器。文件在 [`server/`](../server) 目录：

   ```sh
   cp cdtk-wg0.conf.example /etc/wireguard/cdtk-wg0.conf   # 填好所有 <PLACEHOLDER>
   chmod 600 /etc/wireguard/cdtk-wg0.conf
   install -m 0755 cdtk-rsd-relay.py /usr/local/lib/cdtk-rsd-relay.py
   install -m 0755 cdtk-input-up.py cdtk-input-down.py /usr/local/sbin/
   install -m 0644 cdtk-rsd-relay.service /etc/systemd/system/
   systemctl daemon-reload
   systemctl enable --now wg-quick@cdtk-wg0 cdtk-rsd-relay
   ```

   `cdtk-input-up.py` 在 WireGuard 接口启动时调用，在系统 `INPUT` 链的最前面放行经 `cdtk-wg0` 回到 `10.7.0.1` 的连接；接口关闭时由 `cdtk-input-down.py` 删除这条规则。

3. 配置手机。把 [`surge/wireguard-relay.example.conf`](../surge/wireguard-relay.example.conf) 里的内容合并进 Surge 当前使用的配置，并填好所有 `<PLACEHOLDER>`。示例里的段名（`CDTK-Client-WG`、`CDTK-Passthrough-WG`）和策略名（`CDTK-Client`、`CDTK-Passthrough`）可以改，改了以后要同步修改策略行里的 `section-name` 和规则里的策略名。

4. 验证：

   ```sh
   CDTK_RSD_HOST=10.7.0.1 cdtk-doctor
   CDTK_RSD_HOST=10.7.0.1 cdtk-install list
   ```

   六步全部通过，并且 `cdtk-install list` 能列出应用，才算通道可用。一条命令跑完再跑下一条：两条同时跑会排队，并且可能出现握手超时。

## 几点说明

- **通道地址是固定的。** 透传会话的 `self-ip`（默认 `10.77.0.3`）是隧道里的地址，写在三处：Surge 透传会话的 `self-ip`、服务器 `cdtk-wg0.conf` 里透传对端的 `AllowedIPs`、服务器 `cdtk-rsd-relay.py` 里的 `TARGET_HOST`。它不需要等于手机当前的 Wi‑Fi 地址：在验证用的手机上，把它换成手机上并不存在的另外两个地址，全部检查同样通过。
- **`10.7.0.1/32` 只由客户端会话持有。** 透传会话的 `allowed-ips` 里不要写这个地址。
- **蜂窝网络下不通。** 在验证用的手机上关掉 Wi‑Fi、改用 5G 以后，WireGuard 仍能握手，但服务器经隧道连接手机的 `49152` 一律被拒绝。试过的地址有 `10.77.0.3`、手机的蜂窝地址和 `198.18.0.1`；另外在透传会话上加过 `interface=pdp_ip0`，结果相同。原因没有定位到。
- **`tun-included-routes`。** Surge 的网络摘要会提示一般不需要配置这一项。示例里保留了 `tun-included-routes = 10.7.0.1/32`；去掉它以后通道是否还能用，没有测试。
- **Surge 更新后仍然可用。** 在验证用的手机上，更新到自报版本 6.100.0（4056）之后，上述 WireGuard 段、策略和规则都还在，通道复测通过。

## 检查与修复

[`tools/cdtk-channel-check.py`](../tools/cdtk-channel-check.py) 检查上面三处的地址是否一致；有不一致时改回固定地址，先备份，任何一步验证失败就自动恢复。之后依次验证两条会话的握手、RPPairing、`cdtk-doctor` 和 `cdtk-install list`。

```sh
python3 tools/cdtk-channel-check.py --dry-run   # 只查看三处配置和计划，不做修改
python3 tools/cdtk-channel-check.py             # 检查、修复并验证
```

服务器地址等个人设置写在脚本同目录的 `cdtk-channel-check.local.json` 里，格式见 [`tools/cdtk-channel-check.local.example.json`](../tools/cdtk-channel-check.local.example.json)。这个文件不要提交。

## 撤掉这条通道

```sh
systemctl disable --now cdtk-rsd-relay wg-quick@cdtk-wg0
```

关闭 `wg-quick@cdtk-wg0` 时，它会自动删除自己加的防火墙规则。之后可以删除这些文件：

```text
/etc/wireguard/cdtk-wg0.conf
/usr/local/lib/cdtk-rsd-relay.py
/usr/local/sbin/cdtk-input-up.py
/usr/local/sbin/cdtk-input-down.py
/etc/systemd/system/cdtk-rsd-relay.service
```

再从 Surge 配置里去掉 [`surge/wireguard-relay.example.conf`](../surge/wireguard-relay.example.conf) 中加入的各行。
