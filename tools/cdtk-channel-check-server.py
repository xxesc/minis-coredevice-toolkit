#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""cdtk-channel-check 的服务器端：由手机端的 cdtk-channel-check.py 经 ssh 调用，不单独使用。

用法（由手机端调用，标准输出只打印一行 JSON）：
    python3 cdtk-channel-check-server.py <status|apply|rollback|probe|ledger> '<json 参数>'
"""
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import time

IFACE = "cdtk-wg0"
WG_CONF = "/etc/wireguard/cdtk-wg0.conf"
RELAY = "/usr/local/lib/cdtk-rsd-relay.py"
UNITS = ["wg-quick@cdtk-wg0", "cdtk-rsd-relay"]
UPSTREAM = "10.77.0.1"
CLIENT_ADDRESS = "10.7.0.1/32"  # 客户端对端持有的地址；不持有它的对端就是透传对端
IPV4 = re.compile(r"^\d{1,3}(?:\.\d{1,3}){3}$")
SINGLE_HOST = re.compile(r"^\d{1,3}(?:\.\d{1,3}){3}/32$")


def sh(cmd, check=True, timeout=90):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if check and p.returncode != 0:
        raise RuntimeError("%s 退出码 %d：%s" % (
            " ".join(cmd), p.returncode, (p.stderr or p.stdout).strip()[:300]))
    return p.returncode, (p.stdout or "").strip()


def read(path):
    with open(path) as f:
        return f.read()


def atomic_write(path, text):
    mode = os.stat(path).st_mode & 0o777
    tmp = path + ".cdtk-switch.tmp"
    with open(tmp, "w") as f:
        f.write(text)
    os.chmod(tmp, mode)
    os.replace(tmp, path)


def archive_dir_of(args):
    """备份目录的根目录；必须是由手机端传入的绝对路径。"""
    archive = args.get("archive_dir") or ""
    if not os.path.isabs(archive) or not os.path.isdir(archive):
        raise RuntimeError("备份目录不存在或不是绝对路径：%r" % archive)
    return os.path.realpath(archive)


def peers(conf):
    """返回配置文件里的 [(PublicKey, AllowedIPs)]。"""
    result, block = [], None
    for line in conf.splitlines():
        s = line.strip()
        if s.startswith("["):
            block = None if s.lower() != "[peer]" else {}
            if block is not None:
                result.append(block)
        elif block is not None and "=" in s:
            key, value = s.split("=", 1)
            block[key.strip().lower()] = value.strip()
    return [(b.get("publickey"), b.get("allowedips")) for b in result]


def passthrough_peer(conf):
    """透传对端的 (PublicKey, 地址)：不持有客户端地址 10.7.0.1/32 的那个对端。"""
    found = [(pub, allowed) for pub, allowed in peers(conf)
             if CLIENT_ADDRESS not in (allowed or "")]
    if len(found) != 1:
        raise RuntimeError("服务器 WireGuard 配置里透传对端不是恰好一个：%s" % [
            allowed for _pub, allowed in peers(conf)])
    pub, allowed = found[0]
    if not pub or not (allowed and SINGLE_HOST.match(allowed)):
        raise RuntimeError("透传对端的 PublicKey 缺失，或 AllowedIPs 不是单个 /32 地址：%r" % allowed)
    return pub, allowed[:-len("/32")]


def relay_target():
    m = re.search(r'(?m)^TARGET_HOST = "([^"]+)"$', read(RELAY))
    return m.group(1) if m else None


def live_allowed_ips():
    _, out = sh(["wg", "show", IFACE, "allowed-ips"], check=False)
    return [" ".join(line.split("\t")[1:]).strip() for line in out.splitlines()]


def unit_state(unit):
    return sh(["systemctl", "is-active", unit], check=False)[1]


def restore(bdir, old, new, pub):
    """把服务器端两份文件和运行状态恢复到 old。"""
    for path in (WG_CONF, RELAY):
        backup = os.path.join(bdir, os.path.basename(path))
        if not os.path.isfile(backup):
            raise RuntimeError("备份缺失：%s" % backup)
        shutil.copy2(backup, path)
    sh(["wg", "set", IFACE, "peer", pub, "allowed-ips", old + "/32"])
    sh(["ip", "route", "replace", old + "/32", "dev", IFACE])
    if new != old:
        sh(["ip", "route", "del", new + "/32", "dev", IFACE], check=False)
    sh(["systemctl", "restart", UNITS[1]])
    return unit_state(UNITS[1])


def cmd_status(_args):
    return {"ok": True,
            "units": {u: unit_state(u) for u in UNITS},
            "peers": [allowed for _pub, allowed in peers(read(WG_CONF))],
            "live_allowed_ips": live_allowed_ips(),
            "relay_target": relay_target(),
            "server_time": sh(["date", "+%Y-%m-%d %H:%M"], check=False)[1]}


def cmd_apply(args):
    new = args["new"]
    archive = archive_dir_of(args)
    if not IPV4.match(new):
        raise RuntimeError("地址格式不合法：%r" % new)
    conf, relay = read(WG_CONF), read(RELAY)
    pub, old = passthrough_peer(conf)
    m = re.search(r'(?m)^TARGET_HOST = "([^"]+)"$', relay)
    if not m:
        raise RuntimeError("中继脚本里没有 TARGET_HOST 行")
    old_line, new_line = "AllowedIPs = %s/32" % old, "AllowedIPs = %s/32" % new
    if conf.count(old_line) != 1:
        raise RuntimeError("服务器 WireGuard 配置里 %s 不是恰好一行" % old_line)

    ts = time.strftime("%Y%m%d-%H%M%S")
    bdir = os.path.join(archive, "cdtk-channel-check-" + ts)
    os.makedirs(bdir, mode=0o700)
    for path in (WG_CONF, RELAY):
        shutil.copy2(path, os.path.join(bdir, os.path.basename(path)))
    with open(os.path.join(bdir, "switch.json"), "w") as f:
        json.dump({"time": ts, "old": old, "new": new}, f)

    atomic_write(WG_CONF, conf.replace(old_line, new_line))
    atomic_write(RELAY, relay[:m.start(1)] + new + relay[m.end(1):])
    try:
        sh(["wg", "set", IFACE, "peer", pub, "allowed-ips", new + "/32"])
        sh(["ip", "route", "replace", new + "/32", "dev", IFACE])
        if new != old:
            sh(["ip", "route", "del", old + "/32", "dev", IFACE], check=False)
        sh(["systemctl", "restart", UNITS[1]])
        state = unit_state(UNITS[1])
        if state != "active":
            raise RuntimeError("中继重启后状态为 %s" % state)
    except Exception as e:
        state = restore(bdir, old, new, pub)
        return {"ok": False, "error": str(e), "backup_dir": bdir,
                "rolled_back": True, "relay_state": state}

    return {"ok": True, "backup_dir": bdir, "old": old, "old_relay": m.group(1), "new": new,
            "relay_state": state, "route": sh(["ip", "route", "get", new], check=False)[1].splitlines()[:1],
            "live_allowed_ips": live_allowed_ips()}


def cmd_rollback(args):
    archive = archive_dir_of(args)
    bdir, new = os.path.realpath(args["backup_dir"]), args["new"]
    if os.path.dirname(bdir) != archive or not os.path.isdir(bdir):
        raise RuntimeError("备份目录不在 %s 下：%s" % (archive, args["backup_dir"]))
    pub, old = passthrough_peer(read(os.path.join(bdir, os.path.basename(WG_CONF))))
    state = restore(bdir, old, new, pub)
    return {"ok": state == "active", "backup_dir": bdir, "old": old, "new": new,
            "relay_state": state, "relay_target": relay_target(),
            "peers": [allowed for _pub, allowed in peers(read(WG_CONF))],
            "live_allowed_ips": live_allowed_ips()}


def cmd_probe(args):
    """从服务器经隧道向手机 49152 发 RPPairing 的首个 hostOptions 握手包，等待回复。"""
    ip = args["ip"]
    payload = {
        "message": {
            "plain": {
                "_0": {
                    "request": {
                        "_0": {
                            "handshake": {
                                "_0": {
                                    "hostOptions": {"attemptPairVerify": True},
                                    "wireProtocolVersion": 19,
                                }
                            }
                        }
                    }
                }
            }
        },
        "originatedBy": "host",
        "sequenceNumber": 0,
    }
    body = json.dumps(payload, separators=(",", ":")).encode()
    packet = b"RPPairing" + struct.pack(">H", len(body)) + body
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            sock.settimeout(8)
            sock.bind((UPSTREAM, 0))
            sock.connect((ip, 49152))
            sock.sendall(packet)
            reply = sock.recv(4096)
    except Exception as e:
        return {"ok": False, "ip": ip, "error": "%s: %s" % (type(e).__name__, e)}
    return {"ok": reply.startswith(b"RPPairing"), "ip": ip, "len": len(reply)}


def cmd_ledger(args):
    """把手机端传来的条目追加到服务器账本；服务器上要装有 ops-append 等三个命令。"""
    path, ledger = args["path"], args.get("ledger_path") or ""
    for name in ("ops-append", "ops-baseline", "ops-reconcile"):
        if not shutil.which(name):
            os.remove(path)
            return {"ok": False, "error": "服务器上没有 %s，未写入账本" % name}
    if not os.path.isabs(ledger) or not os.path.isfile(ledger):
        os.remove(path)
        return {"ok": False, "error": "账本不存在或不是绝对路径：%r" % ledger}
    _, out = sh(["ops-append", ledger, path])
    os.remove(path)
    _, baseline = sh(["ops-baseline"], check=False, timeout=180)
    _, reconcile = sh(["ops-reconcile"], check=False, timeout=180)
    return {"ok": True, "append": out, "baseline": baseline, "reconcile": reconcile}


COMMANDS = {"status": cmd_status, "apply": cmd_apply, "rollback": cmd_rollback,
            "probe": cmd_probe, "ledger": cmd_ledger}


def main():
    try:
        command = sys.argv[1]
        args = json.loads(sys.argv[2]) if len(sys.argv) > 2 else {}
        result = COMMANDS[command](args)
    except Exception as e:
        result = {"ok": False, "error": "%s: %s" % (type(e).__name__, e)}
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    sys.exit(main())
