"""cdtk_daemon_client: 极轻量的 cdtk 守护进程客户端（只依赖标准库）。

每个 cdtk-* 工具在开头调用 proxy_if_running(tool)：
  - 守护进程在跑 → 把这次调用交给它执行（省掉每条命令 10–20s 的导入 + 3s 握手）
  - 没在跑 → 默认自动拉起（CDTK_DAEMON_AUTOSTART=0 关闭），失败则本地执行
  - CDTK_NO_DAEMON=1 → 完全跳过守护进程
  - `-h/--help` → 本地解析，不拉起守护进程

`cdtk-daemon` CLI 也用这里的 connect/request/start：以前两边各抄了一份
socket 连接和拉起逻辑，改一处忘另一处就会出「连不上 / 起不来」这类怪问题。
"""

import json
import os
import socket
import subprocess
import sys
import time

SOCK_DIR = os.environ.get("CDTK_DAEMON_DIR", "/tmp/cdtk-daemon")
SOCK_PATH = os.path.join(SOCK_DIR, "daemon.sock")


def connect(timeout=1.0):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(timeout)
    try:
        s.connect(SOCK_PATH)
        return s
    except OSError:
        s.close()
        return None


def request(obj, timeout=2.0):
    """发一条请求收一条 JSON 响应；连不上返回 None。"""
    s = connect(timeout)
    if s is None:
        return None
    try:
        s.settimeout(timeout)
        s.sendall(json.dumps(obj).encode() + b"\n")
        data = s.recv(4096)
        return json.loads(data.decode()) if data else None
    except Exception:
        return None
    finally:
        try:
            s.close()
        except Exception:
            pass


def ping(timeout=1.0):
    return request({"cmd": "ping"}, timeout)


def daemon_py_path():
    try:
        import importlib.util
        spec = importlib.util.find_spec("cdtk_daemon")
        if spec and spec.origin:
            return spec.origin
    except Exception:
        pass
    return None


def start_daemon(wait=8.0):
    """后台拉起守护进程并等它就绪；返回已连接的 socket 或 None。"""
    py = daemon_py_path()
    if not py:
        return None
    try:
        os.makedirs(SOCK_DIR, exist_ok=True)
        try:
            os.chmod(SOCK_DIR, 0o700)
        except OSError:
            pass
        log = open(os.path.join(SOCK_DIR, "daemon.log"), "ab")
        subprocess.Popen(
            [sys.executable, py, "serve"],
            stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            start_new_session=True, close_fds=True,
        )
    except Exception:
        return None
    deadline = time.time() + wait
    while time.time() < deadline:
        s = connect(timeout=0.3)
        if s is not None:
            return s
        time.sleep(0.1)
    return None


def _stream(sock, req):
    sock.settimeout(None)
    sock.sendall(json.dumps(req).encode() + b"\n")
    buf = b""
    while True:
        chunk = sock.recv(65536)
        if not chunk:
            break
        buf += chunk
        while b"\n" in buf:
            line, buf = buf.split(b"\n", 1)
            if not line.strip():
                continue
            msg = json.loads(line.decode("utf-8", "replace"))
            if msg.get("done"):
                return int(msg.get("rc", 0))
            if "out" in msg:
                sys.stdout.write(msg["out"])
                sys.stdout.flush()
            if "err" in msg:
                sys.stderr.write(msg["err"])
                sys.stderr.flush()
    return None


def proxy_if_running(tool):
    """如果守护进程可用，把当前命令交给它执行并退出；否则直接返回（本地继续）。"""
    if os.environ.get("CDTK_INSIDE_DAEMON") == "1":
        return
    if os.environ.get("CDTK_NO_DAEMON") == "1":
        return
    argv = sys.argv[1:]
    if any(a in ("-h", "--help") for a in argv):
        return

    # 安全闸门必须在客户端先过：守护进程是独立进程，看不到这次命令的
    # CDTK_CONFIRM 环境变量；不在这里拦，daemon 路径会把不可逆命令放过去。
    try:
        from cdtk_guard import enforce as _guard_enforce
    except ImportError:
        _guard_enforce = None
    if _guard_enforce is not None:
        _guard_enforce(tool, list(argv))

    if tool == "cdtk-doctor":
        # 体检会自己开一条裸 RSD 会话（pair-verify + createListener），
        # 那会把守护进程持有的隧道顶掉 —— 明确提示，不要静默互踩。
        if ping() is not None:
            sys.stderr.write(
                "cdtk-daemon 正在运行并持有设备隧道；cdtk-doctor 会另开一条 RSD 会话把它顶掉。\n"
                "请先 `cdtk-daemon stop` 再跑体检（或 CDTK_NO_DAEMON=1 跳过守护进程）。\n"
            )
            sys.exit(2)
        return

    sock = connect(timeout=0.5)
    if sock is None:
        if os.environ.get("CDTK_DAEMON_AUTOSTART", "1") == "0":
            return
        sock = start_daemon()
        if sock is None:
            return

    try:
        rc = _stream(sock, {"tool": tool, "argv": argv, "cwd": os.getcwd()})
        if rc is None:
            sys.stderr.write(
                "cdtk-daemon 中途断开（可能被系统回收内存）。可重试，或 CDTK_NO_DAEMON=1 走本地执行。\n")
            sys.exit(1)
    except Exception:
        # 已经交给守护进程了，失败就直接报错，不再本地重跑一遍
        sys.stderr.write("cdtk-daemon 执行失败（可试 `cdtk-daemon stop` 后重试，或 CDTK_NO_DAEMON=1 走本地）\n")
        sys.exit(1)
    finally:
        try:
            sock.close()
        except Exception:
            pass
    sys.exit(rc)
