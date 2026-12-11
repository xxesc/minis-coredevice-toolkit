# CDTK Loopback with Surge WireGuard and a Relay Server

**English | [中文](WIREGUARD_RELAY_zh.md)**

Surge's manual marks the `reflect` action of `[IP Rewrite]` as removed in iOS 6.2.0+ and Mac 6.13.0+ (see [Surge loopback setup](SURGE_LOOPBACK.md)). This path does not use `reflect`. Surge stays the only app involved on the phone: its built-in WireGuard carries connections to `10.7.0.1` to a relay server you administer, and the server sends each connection back to the phone's iOS `remoted`. No separate WireGuard app is needed.

It was verified on one iPhone 14 (iOS 27.2.1) with the Surge build that reports itself as 6.100.0 (4056). Other devices, iOS versions and Surge versions were not tested.

## How it works

```
cdtk-* ──► 10.7.0.1:49152
             │  Surge session A (self-ip 10.77.0.2)
             ▼
      cdtk-rsd-relay on the relay server, listening on 10.7.0.1, ports 49152 and 62078–65535
             │  each connection is forwarded to the same port on the phone
             ▼
      Surge session B (self-ip 10.77.0.3, peer-passthrough-ports allows the same ports)
             │  handed to the iOS system network stack
             ▼
      iOS remoted answers on 49152
```

- 49152 is the RPPairing listener port of `remoted`.
- 62078–65535 are the listener ports RSD hands out at run time. Commands such as `cdtk-install` use them, so the relay covers this range.

## What you need

- A Linux server you can sign in to as root, with the WireGuard tools (`wg`, `wg-quick`) and nftables installed.
- The phone must be able to reach UDP port 51820 on the server. If a firewall or security group does not allow a new port, the WireGuard handshake can travel through a proxy policy you already have on that server: add `underlying-proxy=<that policy>` to both WireGuard policy lines and set `endpoint` to the address that proxy listens on, on the server.
- Surge running on the phone.

## Setup

1. Generate the keys: one key pair each for the server, the client session and the passthrough session, plus a preshared key for the passthrough session.

   ```sh
   wg genkey | tee server.key | wg pubkey > server.pub
   wg genkey | tee client.key | wg pubkey > client.pub
   wg genkey | tee passthrough.key | wg pubkey > passthrough.pub
   wg genpsk > passthrough.psk
   ```

2. Set up the server. The files are in [`server/`](../server):

   ```sh
   cp cdtk-wg0.conf.example /etc/wireguard/cdtk-wg0.conf   # fill in every <PLACEHOLDER>
   chmod 600 /etc/wireguard/cdtk-wg0.conf
   install -m 0755 cdtk-rsd-relay.py /usr/local/lib/cdtk-rsd-relay.py
   install -m 0755 cdtk-input-up.py cdtk-input-down.py /usr/local/sbin/
   install -m 0644 cdtk-rsd-relay.service /etc/systemd/system/
   systemctl daemon-reload
   systemctl enable --now wg-quick@cdtk-wg0 cdtk-rsd-relay
   ```

   `cdtk-input-up.py` runs when the WireGuard interface comes up. It puts one rule at the top of the system `INPUT` chain that allows connections arriving through `cdtk-wg0` for `10.7.0.1`. `cdtk-input-down.py` removes that rule when the interface goes down.

3. Set up the phone. Merge the lines in [`surge/wireguard-relay.example.conf`](../surge/wireguard-relay.example.conf) into the profile Surge is using, and fill in every `<PLACEHOLDER>`. The section names (`CDTK-Client-WG`, `CDTK-Passthrough-WG`) and policy names (`CDTK-Client`, `CDTK-Passthrough`) in the example can be changed. If you change them, also change `section-name` in the policy lines and the policy name in the rule.

4. Verify:

   ```sh
   CDTK_RSD_HOST=10.7.0.1 cdtk-doctor
   CDTK_RSD_HOST=10.7.0.1 cdtk-install list
   ```

   The channel works when all six checks pass and `cdtk-install list` returns the list of apps. Run one command at a time: running both together makes them queue, and the handshake can then time out.

## Notes

- **The channel address is fixed.** The `self-ip` of the passthrough session (`10.77.0.3` by default) is an address inside the tunnel. It is written in three places: `self-ip` of the passthrough session in Surge, `AllowedIPs` of the passthrough peer in `cdtk-wg0.conf` on the server, and `TARGET_HOST` in `cdtk-rsd-relay.py` on the server. It does not have to equal the Wi-Fi address of the phone. On the phone used for verification, the same checks also passed with two other addresses that do not exist on the phone.
- **Only the client session holds `10.7.0.1/32`.** Leave it out of `allowed-ips` in the passthrough session.
- **It does not work on cellular data.** On the phone used for verification, with Wi-Fi off and 5G on, WireGuard still completed its handshake, but every connection that the server made to port 49152 on the phone through the tunnel was refused. The addresses tried were `10.77.0.3`, the phone's cellular address and `198.18.0.1`. Adding `interface=pdp_ip0` to the passthrough session gave the same result. The cause was not found.
- **`tun-included-routes`.** Surge's network summary says this setting is rarely needed. The example keeps `tun-included-routes = 10.7.0.1/32`. Whether the channel still works without it was not tested.
- **It survived a Surge update.** On the phone used for verification, the WireGuard sections, policies and rule above were still present after updating to the build that reports itself as 6.100.0 (4056), and the channel passed the checks again.

## Check and repair

[`tools/cdtk-channel-check.py`](../tools/cdtk-channel-check.py) checks that the three places above hold the same address. If they differ, it sets them back to the fixed address: it takes a backup first and restores the previous configuration when any check fails. It then verifies the handshake of both sessions, RPPairing, `cdtk-doctor` and `cdtk-install list`.

```sh
python3 tools/cdtk-channel-check.py --dry-run   # show the three settings and the plan, change nothing
python3 tools/cdtk-channel-check.py             # check, repair and verify
```

Personal settings such as the server go in `cdtk-channel-check.local.json`, next to the script. See [`tools/cdtk-channel-check.local.example.json`](../tools/cdtk-channel-check.local.example.json) for the format. Do not commit that file.

## Removing the channel

```sh
systemctl disable --now cdtk-rsd-relay wg-quick@cdtk-wg0
```

When `wg-quick@cdtk-wg0` goes down, it removes the firewall rule it added. After that, these files can be deleted:

```text
/etc/wireguard/cdtk-wg0.conf
/usr/local/lib/cdtk-rsd-relay.py
/usr/local/sbin/cdtk-input-up.py
/usr/local/sbin/cdtk-input-down.py
/etc/systemd/system/cdtk-rsd-relay.service
```

Then remove the lines added from [`surge/wireguard-relay.example.conf`](../surge/wireguard-relay.example.conf) from the Surge profile.
