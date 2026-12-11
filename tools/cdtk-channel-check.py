#!/usr/bin/env python3
# -*- coding: utf utf-8 -*-
"""检查并修复 CDTK 透传通道的三处地址配置，然后逐项验证。

CDTK 的透传通道（见 references/WIREGUARD_RELAY.md）使用一个固定的隧道地址（默认 10.77.0.3），
写在三处：

    Surge 当前配置里透传会话那个 WireGuard 段的 self-ip
    中继服务器 /etc/wireguard/cdtk-wg0.conf 里透传对端的 AllowedIPs
    中继服务器 /usr/lib/../usr/local/lib/cdtk-rsd-relay.py 的 TARGET_HOST

这个地址不随手机所在的 Wi‑Fi 变化。运行本脚本时，三处里与固定地址不同的会被改回去（先备份，
任一步失败自动恢复），然后按顺序验证：Surge 两条 WireGuard 会话握手，服务器经隧道向手机 49152
发 RPPairing 握手并收到回复，cdtk-doctor，cdtk-install list。

个人环境的不同之处（服务器地址、段名、是否记账）写在与本脚本同目录的
cdtk-channel-check.local.json 里，不要提交；格式见同目录的 cdtk-channel-check.local.example.json。
命令行参数优先于配置文件。

用法（在 Minis 终端里运行，需要 Surge 已打开）：

    cdtk-channel-check                   检查、修复并验证
    cdtk-channel-check --dry-run         只查看三处配置和计划，不做修改
    cdtk-channel-check --address 地址     把通道地址改成指定的地址（默认 10.77.0.3）
    cdtk-channel-check --host 用户@主机   本次使用的中继服务器（ssh 目标）
    cdtk-channel-check --ledger          把结果追加到服务器的运维账本（默认不写）
    cdtk-channel-check --operator 名字 --note 目的
                                         写入账本时使用的操作者和目的
"""
import argparse
import hashlib
import ipaddress
import json
import os
import re
import shlex
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.realpath(__file__))
LOCAL_HELPER = os.path.join(HERE, "cdtk-channel-check-server.py")
LOCAL_CONFIG = os.path.join(HERE, "cdtk-channel-check.local.json")
REMOTE_HELPER = "/usr/local/lib/cdtk-channel-check-server.py"
RSD_HOST = "10.7.0.1"  # cdtk-* 默认连接的入口地址
WIFI_NETWORKS = ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10")
SELF_IP_LINE = re.compile(r"(?m)^self-ip = (\S+)$")

# 默认值，与 surge/wireguard-relay.example.conf 和 server/ 目录里的文件一致。
DEFAULTS = {
    "ssh_host": "",  # 必填：中继服务器的 ssh 目标，例如 root@relay.example.com
    "ledger": False,  # 服务器上装有 ops-append / ops-baseline / ops-reconcile 时设为 true
    "ledger_path": "/root/ops-ledger.md",
    "ledger_node": "",  # 账本条目里的节点名；留空时使用 ssh_host
    "archive_dir": "/root/ops/archive",
    "channel_address": "10.77.0.3",
    # Surge 里的段名和策略名；与示例配置不同时在这里改
    "passthrough_section": "WireGuard CDTK-Passthrough-WG",
    "client_policy": "CDTK-Client",
    "passthrough_policy": "CDTK-Passthrough",
}


class UserError(Exception):
    """需要让使用者看到并中止的原因。"""


def say(message):
    print(message, flush=True)


def sh(cmd, timeout, stdin=None, env=None):
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout,
                           input=stdin, env=env)
    except FileNotFoundError:
        raise UserError("找不到命令：%s" % cmd[0])
    except subprocess.TimeoutExpired:
        raise UserError("命令超时：%s" % cmd[0])
    return p.returncode, p.stdout, p.stderr


def load_config(args):
    """合并默认值、配置文件和命令行参数，并检查必填项。"""
    config = dict(DEFAULTS)
    if os.path.isfile(LOCAL_CONFIG):
        try:
            with open(LOCAL_CONFIG) as f:
                saved = json.load(f)
        except ValueError as error:
            raise UserError("配置文件 %s 不是合法的 JSON：%s" % (LOCAL_CONFIG, error))
        if not isinstance(saved, dict):
            raise UserError("配置文件 %s 的内容应当是一个 JSON 对象" % LOCAL_CONFIG)
        unknown = sorted(set(saved) - set(DEFAULTS))
        if unknown:
            raise UserError("配置文件 %s 里有不认识的键：%s" % (LOCAL_CONFIG, "、".join(unknown)))
        config.update(saved)
    if args.host:
        config["ssh_host"] = args.host
    if args.ledger is not None:
        config["ledger"] = args.ledger
    if args.address:
        config["channel_address"] = args.address
    if not config["ssh_host"]:
        raise UserError("没有指定中继服务器：用 --host 用户@主机，或在 %s 里设置 ssh_host。"
                        % LOCAL_CONFIG)
    return config


def surge(tool, args):
    rc, out, err = sh(["minis-mcp-cli", "call", "surge", tool,
                       json.dumps(args, ensure_ascii=False)], 120)
    try:
        data = json.loads(out)
    except ValueError:
        raise UserError("Surge 控制接口没有返回有效结果（退出码 %d）：%s" % (
            rc, (err or out).strip()[:200]))
    if "result" not in data:
        raise UserError("Surge 控制接口不可达，请先打开 Surge 再运行。")
    result = data["result"]
    text = "".join(c.get("text", "") for c in result.get("content", [])
                   if c.get("type") == "text")
    return not result.get("isError"), text


def server(cfg, command, args, timeout=120, stdin=None):
    remote = "python3 %s %s %s" % (shlex.quote(REMOTE_HELPER), command,
                                  shlex.quote(json.dumps(args)))
    ssh = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", cfg["ssh_host"]]
    rc, out, err = sh(ssh + [remote], timeout, stdin=stdin)
    lines = [line for line in out.splitlines() if line.strip()]
    try:
        return json.loads(lines[-1])
    except (IndexError, ValueError):
        raise UserError("服务器端 %s 没有返回结果（退出码 %d）：%s" % (
            command, rc, (err or out).strip()[:300]))


def ensure_server_helper(cfg):
    """服务器端助手不存在或版本不同时先上传；返回是否上传了。"""
    if not os.path.isfile(LOCAL_HELPER):
        raise UserError("缺少服务器端脚本：%s" % LOCAL_HELPER)
    with open(LOCAL_HELPER, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    ssh = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", cfg["ssh_host"]]
    rc, out, _ = sh(ssh + ["sha256sum %s 2>/dev/null | cut -d ' ' -f1"
                           % shlex.quote(REMOTE_HELPER)], 60)
    if out.strip() == digest:
        return False
    with open(LOCAL_HELPER) as f:
        body = f.read()
    tmp = "/tmp/cdtk-channel-check-server.py.upload"
    rc, out, err = sh(ssh + ["cat > %s && install -m 0755 %s %s && rm -f %s" % (
        shlex.quote(tmp), shlex.quote(tmp), shlex.quote(REMOTE_HELPER),
        shlex.quote(tmp))], 60, stdin=body)
    if rc != 0:
        raise UserError("上传服务器端脚本失败：%s" % (err or out).strip()[:300])
    say("已更新服务器端脚本：%s" % REMOTE_HELPER)
    return True


def check_address(address):
    try:
        ip = ipaddress.ip_address(address)
    except ValueError:
        raise UserError("地址格式不正确：%s" % address)
    if not any(ip in ipaddress.ip_network(n) for n in WIFI_NETWORKS) or str(ip) == RSD_HOST:
        raise UserError("地址 %s 不是内网地址，或与通道使用的 %s 冲突。" % (address, RSD_HOST))


def network_description():
    """手机当前的网络类型和 Wi‑Fi 地址，只用于显示；读取不到时返回空字符串。"""
    try:
        ok, text = surge("get_network_summary", {})
        if not ok:
            return ""
        summary = json.loads(text)
    except (ValueError, UserError):
        return ""
    lines = [(str(line.get("title", "")), str(line.get("content", "")))
             for section in summary.get("sections", []) for line in section.get("lines", [])]
    kind = ""
    for title, content in lines:
        lowered = title.lower()
        if content.strip() and ("接口类型" in title or "interface type" in lowered):
            kind = content.strip()
    address = ""
    for _title, content in lines:
        found = re.search(r"IPv4 Address:\s*(\d{1,3}(?:\.\d{1,3}){3})", content)
        if found:
            address = found.group(1)
            break
    if not kind:
        return ""
    return kind + ("，地址 %s" % address if address else "")


def section_title(cfg):
    return "[%s]" % cfg["passthrough_section"]


def read_section(cfg):
    """返回 Surge 里透传会话那个 WireGuard 段的 (revision, 内容)。"""
    name = cfg["passthrough_section"]
    ok, text = surge("get_profile_section", {"section": name})
    if not ok:
        raise UserError("读取 Surge 的 %s 段失败：%s" % (section_title(cfg), text[:200]))
    head, separator, body = text.partition("\n\n")
    revision = re.search(r"(?m)^Revision:\s*(\S+)$", head)
    if not separator or not revision:
        raise UserError("无法解析 Surge 的 %s 段" % section_title(cfg))
    return revision.group(1), body


def write_section(cfg, body, revision):
    name = cfg["passthrough_section"]
    ok, text = surge("replace_profile_section", {
        "section": name, "content": body, "revision": revision})
    if not ok:
        raise UserError("写入 Surge 的 %s 段失败：%s" % (section_title(cfg), text[:200]))


def policy_names(cfg):
    return [cfg["passthrough_policy"], cfg["client_policy"]]


def handshakes_ok(cfg):
    """触发并检查两条 WireGuard 会话的握手，返回 (是否都成功, 结果)。"""
    result = {}
    for _attempt in range(3):
        ok, text = surge("test_policies", {"policies": policy_names(cfg), "test": "latency"})
        try:
            result = json.loads(text) if ok else {"error": text[:200]}
        except ValueError:
            result = {"error": text[:200]
                     }
        if ok and len(result) == 2 and all(
                isinstance(v, dict) and not v.get("error") for v in result.values()):
            return True, result
        time.sleep(3)
    return False, result


def verify(cfg, address):
    """逐项验证通道，返回 (是否全部通过, 证据列表)；一旦失败就停止后面的检查。"""
    ok, result = handshakes_ok(cfg)
    names = policy_names(cfg)
    if ok:
        outcome = "通过"
    else:
        missing = [name for name in names if not isinstance(result.get(name), dict)]
        outcome = "未通过" + ("，没有返回结果的策略：%s（请检查配置里的策略名）" % "、".join(missing)
                              if missing else "")
        outcome += "：%s" % json.dumps(result, ensure_ascii=False)[:300]
    evidence = ["Surge 的 %s、%s 两条策略握手%s" % (names[0], names[1], outcome)]
    if not ok:
        return False, evidence

    probe = server(cfg, "probe", {"ip": address})
    if not probe.get("ok"):
        evidence.append("服务器经隧道连接 %s:49152 没有收到 RPPairing 回复：%s" % (
            address, probe.get("error", "回复为空")[:200]))
        return False, evidence
    evidence.append("服务器经隧道连接 %s:49152，收到手机 RPPairing 回复 %s 字节" % (
        address, probe.get("len")))

    rc, out, err = sh(["cdtk-doctor"], 240, env=dict(os.environ, CDTK_RSD_HOST=RSD_HOST))
    if rc != 0:
        evidence.append("cdtk-doctor 未通过（退出码 %d）：%s" % (
            rc, (err or out).strip().splitlines()[-1][:200]))
        return False, evidence
    evidence.append("cdtk-doctor 六步全部通过")

    rc, out, err = sh(["cdtk-install", "list"], 120,
                      env=dict(os.environ, CDTK_RSD_HOST=RSD_HOST))
    if rc != 0:
        evidence.append("cdtk-install list 未通过（退出码 %d）：%s" % (
            rc, (err or out).strip().splitlines()[-1][:200]))
        return False, evidence
    found = re.search(r"共查询到\s*(\d+)\s*个", out)
    count = found.group(1) if found else sum(
        1 for line in out.splitlines()
        if re.search(r"\s[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+\s*$", line))
    evidence.append("cdtk-install list 通过，列出 %s 个应用" % count)
    return True, evidence


def build_action(uploaded, old_surge, old_relay, target, applied, server_applied,
                 surge_changed, title):
    """账本条目的「动作」一行：只列出本次实际做了的操作。"""
    parts = ["运行 `cdtk-channel-check`（经 ssh 调用服务器上的 `%s`）" % REMOTE_HELPER]
    if uploaded:
        parts.append("更新服务器端脚本 `%s`" % REMOTE_HELPER)
    if server_applied:
        parts.append("修改 `/etc/wireguard/cdtk-wg0.conf` 透传对端 AllowedIPs %s/32 → %s/32 和 "
                     "`/usr/local/lib/cdtk-rsd-relay.py` 的 TARGET_HOST %s → %s，并重启 cdtk-rsd-relay"
                     % (old_relay, target, old_relay, target))
    if surge_changed:
        parts.append("修改 Surge 当前配置 %s 段的 self-ip %s → %s" % (title, old_surge, target))
    if len(parts) == 1:
        parts.append("未修改任何文件")
    return "；".join(parts)


def write_ledger(cfg, server_time, operator, kind, note, action, result, evidence):
    """把一条记录上传给服务器端助手，由它调用 ops-append 写入账本；返回账本工具的输出。"""
    name = operator or "未署名"
    lines = ["### %s · %s · %s · %s" % (server_time, name, cfg["ledger_node"] or cfg["ssh_host"],
                                       kind),
             "目标：CDTK 透传通道（Surge WireGuard 透传会话、中继服务器 cdtk-wg0 与 "
             "cdtk-rsd-relay）",
             "目的：%s" % (note or "未填写"),
             "动作·命令：%s" % action,
             "结果：%s" % result,
             "影响·证据：%s" % evidence,
             ""]
    rc, out, err = sh(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", cfg["ssh_host"],
                       "umask 077 && cat > /tmp/cdtk-channel-check.entry.md"], 60,
                      stdin="\n".join(lines))
    if rc != 0:
        say("⚠️ 账本条目上传失败：%s" % (err or out).strip()[:200])
        return None
    try:
        return server(cfg, "ledger", {"path": "/tmp/cdtk-channel-check.entry.md",
                                      "ledger_path": cfg["ledger_path"]}, timeout=400)
    except UserError as error:
        say("⚠️ 账本条目没有写入：%s" % error)
        return None


def report_ledger(record):
    if not record:
        return
    if record.get("ok"):
        say("服务器账本已写入：%s" % (record.get("append") or "完成").strip()[:200])
        status = str(record.get("reconcile") or "").strip()
        say("对账结果：%s" % (status[:200] or "无输出"))
    else:
        say("⚠️ 账本条目没有写入：%s" % record.get("error"))


def finish(ok, record, ledger):
    if ok and ledger and not (record and record.get("ok")):
        say("⚠️ 配置已处理，但服务器账本没有写入成功；变更在账本落笔前不算完成，请补记。")
        return 3
    return 0 if ok else 1


def roll_back(cfg, target, backup_dir, server_applied, surge_changed, body, title):
    """把 Surge 和服务器恢复到运行前的配置；返回说明恢复结果的文字列表。"""
    notes = []
    if surge_changed:
        revision, _current = read_section(cfg)
        try:
            write_section(cfg, body, revision)
            notes.append("Surge 的 %s 段已恢复" % title)
        except UserError as error:
            notes.append("恢复 Surge 的 %s 段失败：%s" % (title, error))
    if server_applied:
        if backup_dir:
            try:
                restored = server(cfg, "rollback", {"backup_dir": backup_dir, "new": target,
                                                     "archive_dir": cfg["archive_dir"]})
            except UserError as error:
                restored = {"ok": False, "error": str(error)}
            if restored.get("ok"):
                notes.append("服务器的透传对端地址和中继目标已恢复为 %s" % restored.get("old"))
            else:
                notes.append("恢复服务器配置失败：%s" % restored.get("error"))
        else:
            notes.append("没有找到服务器端修改前的备份，未能恢复服务器配置")
    return notes


def run(args, cfg):
    check_address(cfg["channel_address"])
    uploaded = ensure_server_helper(cfg)
    status = server(cfg, "status", {})
    if not status.get("ok"):
        raise UserError("读取服务器状态失败：%s" % status.get("error"))
    down = [name for name, state in status["units"].items() if state != "active"]
    if down:
        raise UserError("服务器服务未运行：%s。未做修改。" % "、".join(down))

    target = cfg["channel_address"]
    title = section_title(cfg)
    network = network_description()
    if network:
        say("手机当前网络：%s" % network)
    say("通道的固定地址：%s%s" % (target, "（手动指定）" if args.address else ""))

    revision, body = read_section(cfg)
    old_values = SELF_IP_LINE.findall(body)
    if len(old_values) != 1:
        raise UserError("Surge 的 %s 段里没有唯一的 self-ip 行，未做修改。" % title)
    old_surge = old_values[0]
    old_relay = status.get("relay_target")
    target32 = target + "/32"
    surge_change = old_surge != target
    server_change = (old_relay != target or target32 not in (status.get("peers") or [])
                     or target32 not in (status.get("live_allowed_ips") or []))
    say("Surge %s 的 self-ip：%s" % (title, old_surge))
    say("服务器 cdtk-wg0.conf 透传对端的 AllowedIPs：%s" % "、".join(status.get("peers") or []))
    say("服务器 cdtk-rsd-relay.py 的 TARGET_HOST：%s" % old_relay)
    say("计划：Surge %s；服务器 %s。" % (
        "不修改" if not surge_change else "把 self-ip 改为 %s" % target,
        "不修改" if not server_change else "把透传对端地址和中继目标改为 %s" % target))
    server_time = status["server_time"]

    if args.dry_run:
        say("--dry-run：未修改任何配置，未做验证。")
        return 0

    if not surge_change and not server_change:
        say("三处配置都与固定地址一致，不修改配置，只做一次验证。")
        ok, evidence = verify(cfg, target)
        for line in evidence:
            say("  · " + line)
        record = None
        if cfg["ledger"]:
            result = "未修改配置；" + ("通道验证全部通过。" if ok else "通道验证未通过。")
            record = write_ledger(
                cfg, server_time, args.operator, "只读排查", args.note,
                build_action(uploaded, old_surge, old_relay, target, None, False, False, title),
                result, "；".join(evidence))
            report_ledger(record)
        say("✅ 通道可用。" if ok else "❌ 通道验证未通过。")
        return finish(ok, record, cfg["ledger"])

    applied, surge_changed, server_applied, evidence = None, False, False, []
    try:
        if server_change:
            applied = server(cfg, "apply", {"new": target, "archive_dir": cfg["archive_dir"]})
            server_applied = bool(applied.get("ok"))
            if not server_applied:
                raise UserError("服务器端切换失败：%s" % applied.get("error"))
        if surge_change:
            new_body, replaced = SELF_IP_LINE.subn("self-ip = %s" % target, body)
            if replaced != 1:
                raise UserError("Surge 的 %s 段里 self-ip 行数量异常，未写入 Surge。" % title)
            write_section(cfg, new_body, revision)
            surge_changed = True
        ok, evidence = verify(cfg, target)
    except UserError as error:
        ok = False
        evidence = evidence + [str(error)]

    action = build_action(uploaded, old_surge, old_relay, target, applied, server_applied,
                          surge_changed, title)
    if ok:
        result = "通道地址为 %s，通道验证全部通过。" % target
        record = None
        if cfg["ledger"]:
            record = write_ledger(cfg, server_time, args.operator, "变更", args.note, action,
                                  result, "；".join(evidence))
        say("✅ " + result)
        for line in evidence:
            say("  · " + line)
        report_ledger(record)
        return finish(ok, record, cfg["ledger"])

    notes = roll_back(cfg, target, (applied or {}).get("backup_dir"), server_applied,
                      surge_changed, body, title)
    after_ok, _result = handshakes_ok(cfg)
    notes.append("恢复后 Surge 握手测试%s" % ("通过" if after_ok else "未通过"))
    result = "把通道地址改为 %s 未通过验证，已恢复到运行前的配置。" % target
    record = None
    if cfg["ledger"]:
        record = write_ledger(cfg, server_time, args.operator, "变更", args.note, action, result,
                             "；".join(evidence + notes))
    say("❌ " + result)
    for line in evidence + notes:
        say("  · " + line)
    report_ledger(record)
    if any("失败" in line for line in notes):
        say("⚠️ 配置没有恢复完成，请手工处理。")
    return 1


def main():
    parser = argparse.ArgumentParser(
        description="检查并修复 CDTK 透传通道的三处地址，然后逐项验证。")
    parser.add_argument("--dry-run", action="store_true", help="只查看配置和计划，不修改任何内容")
    parser.add_argument("--address", help="通道使用的固定地址（默认 10.77.0.3）")
    parser.add_argument("--host", help="本次使用的中继服务器（ssh 目标）")
    parser.add_argument("--ledger", dest="ledger", action="store_true", default=None,
                        help="把结果追加到服务器的运维账本")
    parser.add_argument("--no-ledger", dest="ledger", action="store_false",
                        help="本次不写服务器账本")
    parser.add_argument("--operator", default="", help="写入账本时使用的操作者名字")
    parser.add_argument("--note", default="", help="写入账本时使用的目的说明")
    args = parser.parse_args()
    try:
        return run(args, load_config(args))
    except UserError as error:
        say("错误：%s" % error)
        return 1


if __name__ == "__main__":
    sys.exit(main())
