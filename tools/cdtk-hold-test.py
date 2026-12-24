#!/usr/bin/env python3
"""cdtk-hold-test — 验证「Wi-Fi 下建立并保持的 cdtk-daemon 会话，切到 5G 后能否继续复用」。

背景：Wi-Fi 下建立并保持的 cdtk-daemon 会话，切到 5G 后能否继续复用（待验证）。

用法（手机 iSH 里，Wi-Fi 在线时启动）:
    python3 tools/cdtk-hold-test.py
    python3 tools/cdtk-hold-test.py --interval 10 --max-fail 5
    python3 tools/cdtk-hold-test.py --cmd "cdtk-install list"

脚本做的事:
  1. 停掉旧 daemon，按测试用环境变量启动一个新 daemon；
  2. 先跑一次心跳（必须成功），然后打印 READY 提示；
  3. 每隔 --interval 秒跑一次同一命令（经 daemon，复用同一个 CoreDeviceSession），
     逐条记录 OK/FAIL、耗时、daemon 的 session 状态；
  4. 连续失败达到 --max-fail、或 daemon 消失、或 --duration 到期后打印摘要退出。

注意:
  - 测试期间不要同时跑其它 cdtk 命令（会互相顶掉隧道）；
  - 任何一条失败命令都会让 daemon 丢弃共享会话（下一条命令重新握手）。
"""

import argparse
import json
import os
import shlex
import shutil
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
SRC = os.path.join(ROOT, "src")

SOCK_DIR = os.environ.get("CDTK_DAEMON_DIR", "/tmp/cdtk-daemon")
SOCK_PATH = os.path.join(SOCK_DIR, "daemon.sock")


def daemon_ping():
    """向 cdtk-daemon 发 ping，返回 dict（含 session/commands/uptime）；不在则 None。"""
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(0.5)
    try:
        s.connect(SOCK_PATH)
        s.sendall(b'{"cmd":"ping"}\n')
        data = s.recv(4096)
        return json.loads(data.decode("utf-8", "replace")) if data else None
    except Exception:
        return None
    finally:
        try:
            s.close()
        except Exception:
            pass


def resolve_bin(name, env):
    """优先用已安装到 PATH 的命令；没有则退回仓库 src/（需补 PYTHONPATH）。"""
    p = shutil.which(name)
    if p:
        return p
    cand = os.path.join(SRC, name)
    if os.path.isfile(cand):
        old = env.get("PYTHONPATH")
        env["PYTHONPATH"] = SRC + (os.pathsep + old if old else "")
        return cand
    return None


def run_cmd(cmd, env, timeout):
    t0 = time.monotonic()
    try:
        r = subprocess.run(
            cmd, env=env,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            timeout=timeout,
        )
        return (r.returncode,
                r.stdout.decode("utf-8", "replace"),
                r.stderr.decode("utf-8", "replace"),
                time.monotonic() - t0)
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b"").decode("utf-8", "replace")
        err = (e.stderr or b"").decode("utf-8", "replace")
        return 124, out, err or ("timeout after %ss" % timeout), time.monotonic() - t0


def short_err(text, limit=300):
    text = " / ".join(l.strip() for l in text.splitlines() if l.strip())
    return text if len(text) <= limit else text[:limit] + "…"


def main():
    ap = argparse.ArgumentParser(
        description="验证 cdtk-daemon 的会话在 Wi-Fi -> 5G 切换后能否继续使用",
        formatter_class=argparse.ArgumentDefaultsHelpFormatter,
    )
    ap.add_argument("--interval", type=float, default=5.0, help="两次心跳之间隔多少秒")
    ap.add_argument("--timeout", type=float, default=60.0, help="单条命令超时（秒）")
    ap.add_argument("--max-fail", type=int, default=3, help="连续失败多少次后停止")
    ap.add_argument("--duration", type=float, default=0.0, help="总时长上限（秒），0 表示不限")
    ap.add_argument("--cmd", default="cdtk-install list", help="心跳命令（默认只读、经 daemon 执行）")
    ap.add_argument("--log", default="/tmp/cdtk-hold-test.log", help="日志追加写入该文件")
    args = ap.parse_args()

    env = os.environ.copy()
    # 测试期间关掉端口扫描 + 固定 49152：5G 下失败要快速返回，不能扫 49152-65535 几分钟。
    env["CDTK_RSD_PORT"] = env.get("CDTK_RSD_PORT", "49152")
    env["CDTK_RSD_SCAN"] = "0"
    env.setdefault("CDTK_DAEMON_IDLE", "3600")
    env["CDTK_DAEMON_AUTOSTART"] = "0"

    daemon_bin = resolve_bin("cdtk-daemon", env)
    if not daemon_bin:
        print("找不到 cdtk-daemon。请先在仓库里运行: sh src/setup.sh", file=sys.stderr)
        return 2

    cmd = shlex.split(args.cmd)
    if not cmd:
        print("--cmd 不能为空", file=sys.stderr)
        return 2
    exe = resolve_bin(cmd[0], env)
    if exe:
        cmd[0] = exe
    elif not os.path.isabs(cmd[0]):
        print("找不到命令: %s" % cmd[0], file=sys.stderr)
        return 2

    logf = open(args.log, "a", buffering=1)

    def emit(line=""):
        print(line, flush=True)
        logf.write(line + "\n")

    def stamp():
        return time.strftime("%Y-%m-%d %H:%M:%S")

    emit("=" * 72)
    emit("[%s] cdtk-hold-test 开始  cmd=%s  interval=%ss" % (stamp(), " ".join(cmd), args.interval))

    # 清掉旧 daemon（旧会话的端口/状态不可信），按测试环境重起
    subprocess.run([daemon_bin, "stop"], env=env,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
    r = subprocess.run([daemon_bin, "start"], env=env,
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=30)
    if r.returncode != 0:
        emit("daemon 启动失败: %s" % short_err(r.stderr.decode("utf-8", "replace") or r.stdout.decode("utf-8", "replace")))
        return 2

    # 第一次心跳：必须成功，否则不是本测试要观察的现象
    rc, out, err, took = run_cmd(cmd, env, args.timeout)
    info = daemon_ping()
    emit("[%s] #001 %s  rc=%s  %.1fs  daemon=%s" % (
        stamp(), "OK  " if rc == 0 else "FAIL", rc, took,
        "session=yes" if (info and info.get("session")) else "session=no/unreachable"))
    if rc != 0:
        emit("  stderr: %s" % short_err(err))
        emit("Wi-Fi 下第一条心跳就失败：请先 cdtk-daemon stop && cdtk-doctor 排查，本测试不适用。")
        return 3

    emit("-" * 72)
    emit("READY: 会话已建立（Wi-Fi 下）。")
    emit("接下来请保持 iSH 在前台、屏幕常亮，关闭 Wi-Fi、打开蜂窝数据（5G），然后看下面的心跳。")
    emit("每 %ss 一条；连续失败 %s 次自动停止，或 Ctrl+C 结束。" % (args.interval, args.max_fail))
    emit("-" * 72)

    ok = 1
    fail = 0
    consec_fail = 0
    first_fail_at = None
    n = 1
    t_start = time.monotonic()
    exit_code = 0
    try:
        while True:
            if args.duration > 0 and time.monotonic() - t_start >= args.duration:
                break
            time.sleep(args.interval)
            n += 1
            rc, out, err, took = run_cmd(cmd, env, args.timeout)
            if rc != 0:
                time.sleep(0.3)  # 等 daemon 丢弃会话的 schedule 跑完
            info = daemon_ping()
            if info is None:
                emit("[%s] #%03d daemon 已消失（被系统挂起/杀死/退出）" % (stamp(), n))
                exit_code = 4
                break
            state = "session=%s cmds=%s" % ("yes" if info.get("session") else "no", info.get("commands"))
            if rc == 0:
                ok += 1
                consec_fail = 0
                emit("[%s] #%03d OK    rc=0   %.1fs  daemon: %s" % (stamp(), n, took, state))
            else:
                fail += 1
                consec_fail += 1
                if first_fail_at is None:
                    first_fail_at = stamp()
                emit("[%s] #%03d FAIL  rc=%s  %.1fs  daemon: %s" % (stamp(), n, rc, took, state))
                emit("       stderr: %s" % short_err(err))
                if consec_fail >= args.max_fail:
                    emit("连续失败 %s 次，停止。" % consec_fail)
                    exit_code = 1
                    break
    except KeyboardInterrupt:
        emit("")
        emit("收到 Ctrl+C，停止。")

    emit("-" * 72)
    emit("摘要: 成功 %s 条 / 失败 %s 条；首次失败时间: %s；日志: %s" % (
        ok, fail, first_fail_at or "无", args.log))
    emit("[%s] cdtk-hold-test 结束" % stamp())
    emit("=" * 72)
    logf.close()
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
