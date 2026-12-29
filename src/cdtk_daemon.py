#!/usr/bin/env python3
"""cdtk_daemon: cdtk 常驻守护进程。

为什么需要它：每条 cdtk-* 命令都要重新付一次 Python 导入（pymobiledevice3 链
约 10–20s）和一次隧道握手（约 3s）。守护进程把这些成本只付一次，之后每条命令
只走一次本地 Unix socket RPC，顺带避免反复 re-attach。

用法（一般由 cdtk-daemon 调用）：
    python3 cdtk_daemon.py serve
"""

import asyncio
import contextlib
import fcntl
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import signal
import sys
import threading
import time
import traceback

# socket 路径与客户端共用一份定义（cdtk_daemon_client），免得两边改岔。
sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
from cdtk_daemon_client import SOCK_DIR, SOCK_PATH  # noqa: E402

PID_PATH = os.path.join(SOCK_DIR, "daemon.pid")
LOG_PATH = os.path.join(SOCK_DIR, "daemon.log")
IDLE_TIMEOUT = float(os.environ.get("CDTK_DAEMON_IDLE", "3600"))   # 空闲多少秒后退出（默认 1 小时）

def _log(msg):
    """守护进程自身的日志（写文件，不受命令的 stdout/stderr 重定向影响）。"""
    try:
        with open(LOG_PATH, "a") as f:
            f.write("%s %s\n" % (time.strftime("%Y-%m-%d %H:%M:%S"), msg))
    except Exception:
        pass


TOOLS = [
    "cdtk-install", "cdtk-ctrl", "cdtk-profile", "cdtk-fs", "cdtk-diag",
    "cdtk-crash", "cdtk-inspect", "cdtk-springboard", "cdtk-proc",
]


def find_tool(tool):
    for d in (os.environ.get("CDTK_SCRIPT_DIR"), "/usr/local/bin", "/root/cdtk/scripts"):
        if d:
            p = os.path.join(d, tool)
            if os.path.isfile(p):
                return p
    return shutil.which(tool)


class _StreamWriter(io.TextIOBase):
    """把工具的 stdout/stderr 变成流式 chunk 发给客户端。"""

    def __init__(self, emit, stream):
        self._emit = emit
        self._stream = stream

    def write(self, s):
        if s:
            self._emit({self._stream: s})
        return len(s)

    def flush(self):
        pass

    def isatty(self):
        return False

    def fileno(self):
        raise io.UnsupportedOperation("fileno")


class Daemon:
    def __init__(self, loop):
        self.loop = loop
        self.session = None
        self.real_cls = None
        self.cds = None
        self.lock = asyncio.Lock()
        self.last_used = time.time()
        self.started = time.time()
        self.modules = {}
        self.patched = False
        self.commands = 0

    # ── 共享会话 ────────────────────────────────────────────────────────
    def patch_coredevice_session(self):
        """把 coredevice_session.CoreDeviceSession 换成「共享会话」代理。"""
        import coredevice_session as cds
        self.cds = cds
        self.real_cls = cds.CoreDeviceSession
        daemon = self

        class _SharedCoreDeviceSession:
            def __init__(self, *a, **kw):
                pass

            async def __aenter__(self):
                return await daemon.ensure_session()

            async def __aexit__(self, *exc):
                return False

        class _NoopLock:
            async def __aenter__(self):
                return self

            async def __aexit__(self, *exc):
                return False

        cds.CoreDeviceSession = _SharedCoreDeviceSession
        cds.session_lock = lambda *a, **k: _NoopLock()
        self.patched = True

    async def ensure_session(self):
        if self.session is not None:
            return self.session
        s = self.real_cls()
        await s.__aenter__()
        self.session = s
        return s

    async def drop_session(self):
        s, self.session = self.session, None
        if s is not None:
            try:
                await s.__aexit__(None, None, None)
            except Exception:
                pass

    def _schedule_drop(self):
        asyncio.ensure_future(self.drop_session())

    # ── 工具加载与执行（在 worker 线程里跑）──────────────────────────────
    def _load_tool(self, tool, path):
        mod = self.modules.get(tool)
        if mod is not None:
            return mod
        name = "cdtk_tool_" + tool.replace("-", "_")
        loader = importlib.machinery.SourceFileLoader(name, path)
        spec = importlib.util.spec_from_loader(name, loader)
        mod = importlib.util.module_from_spec(spec)
        sys.modules[name] = mod
        try:
            loader.exec_module(mod)
        except Exception:
            sys.modules.pop(name, None)
            raise
        self.modules[tool] = mod
        return mod

    def _run_tool(self, req, emit):
        tool = req.get("tool")
        argv = req.get("argv") or []
        if tool not in TOOLS:
            emit({"err": "cdtk-daemon: 未知工具 %r\n" % tool})
            return 127
        path = find_tool(tool)
        if not path:
            emit({"err": "cdtk-daemon: 找不到工具脚本 %s\n" % tool})
            return 127
        try:
            mod = self._load_tool(tool, path)
        except Exception:
            emit({"err": "cdtk-daemon: 加载 %s 失败:\n%s" % (path, traceback.format_exc())})
            return 127

        out = _StreamWriter(emit, "out")
        err = _StreamWriter(emit, "err")
        old_argv = sys.argv
        sys.argv = [tool] + list(argv)
        rc = 0
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                try:
                    r = mod.main()
                    if isinstance(r, int):
                        rc = r
                except SystemExit as e:
                    code = e.code
                    rc = code if isinstance(code, int) else (0 if code is None else 1)
                except KeyboardInterrupt:
                    rc = 130
                except Exception as e:          # 与各工具 __main__ 的兜底一致
                    print("❌ %s" % e, file=sys.stderr)
                    rc = 1
        finally:
            sys.argv = old_argv
        if rc != 0:
            # 失败后丢弃共享会话：可能是隧道已死（锁屏 / 代理断开 / 设备拒绝），
            # 下一条命令重新握手即可，代价只有一次 ~3s。
            self.loop.call_soon_threadsafe(self._schedule_drop)
        return rc


async def _handle_client(daemon, reader, writer):
    try:
        line = await reader.readline()
        if not line:
            writer.close()
            return
        try:
            req = json.loads(line.decode("utf-8", "replace"))
        except Exception:
            writer.write(b'{"err":"bad request"}\n{"done":true,"rc":2}\n')
            await writer.drain()
            writer.close()
            return

        cmd = req.get("cmd")
        if cmd == "ping":
            writer.write((json.dumps({
                "pong": True, "pid": os.getpid(),
                "session": daemon.session is not None,
                "uptime": round(time.time() - daemon.started, 1),
                "commands": daemon.commands,
                "idle": round(time.time() - daemon.last_used, 1),
            }) + "\n").encode())
            await writer.drain()
            writer.close()
            return
        if cmd == "shutdown":
            writer.write(b'{"bye":true}\n')
            await writer.drain()
            writer.close()
            daemon.loop.call_soon(daemon.loop.stop)
            return

        q = asyncio.Queue()

        def emit(item):
            daemon.loop.call_soon_threadsafe(q.put_nowait, item)

        def work():
            _t0 = time.time()
            try:
                rc = daemon._run_tool(req, emit)
            except BaseException as e:
                _log("command %s %s raised %r\n%s" % (req.get("tool"), req.get("argv"), e, traceback.format_exc()))
                emit({"err": traceback.format_exc()})
                rc = 1
            _log("tool=%s argv=%s rc=%s took=%.1fs" % (req.get("tool"), req.get("argv"), rc, time.time() - _t0))
            emit(None)
            return rc

        async with daemon.lock:
            daemon.last_used = time.time()
            fut = daemon.loop.run_in_executor(None, work)
            while True:
                item = await q.get()
                if item is None:
                    break
                writer.write((json.dumps(item, ensure_ascii=False) + "\n").encode())
                await writer.drain()
            rc = await fut
            daemon.commands += 1
            daemon.last_used = time.time()
            writer.write((json.dumps({"done": True, "rc": rc}) + "\n").encode())
            await writer.drain()
        writer.close()
    except Exception:
        _log("handle_client error\n" + traceback.format_exc())
        try:
            writer.write((json.dumps({"err": traceback.format_exc()}) + "\n").encode())
            writer.write(b'{"done":true,"rc":1}\n')
            await writer.drain()
            writer.close()
        except Exception:
            pass


async def _idle_watch(daemon):
    while True:
        await asyncio.sleep(15)
        if time.time() - daemon.last_used > IDLE_TIMEOUT:
            return


def serve():
    os.makedirs(SOCK_DIR, exist_ok=True)
    try:
        os.chmod(SOCK_DIR, 0o700)
    except Exception:
        pass
    # 单实例：同时只允许一个守护进程（两个会各自开隧道互相顶掉，还会抢同一个 socket）
    lock_fd = os.open(os.path.join(SOCK_DIR, "daemon.lock"), os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        _log("another daemon is already running, exiting")
        return 0
    try:
        os.unlink(SOCK_PATH)
    except FileNotFoundError:
        pass
    except OSError:
        pass

    loop = asyncio.new_event_loop()
    asyncio.set_event_loop(loop)
    daemon = Daemon(loop)

    # 工具里的 asyncio.run(...) 改投到守护进程的 loop 上执行（它们在 worker 线程里调用）。
    def _patched_run(coro, **kw):
        if threading.current_thread() is threading.main_thread():
            raise RuntimeError("cdtk-daemon: asyncio.run() 不能在 loop 线程里调用")
        return asyncio.run_coroutine_threadsafe(coro, loop).result()

    asyncio.run = _patched_run

    daemon.patch_coredevice_session()
    os.environ["CDTK_INSIDE_DAEMON"] = "1"

    server = loop.run_until_complete(
        asyncio.start_unix_server(lambda r, w: _handle_client(daemon, r, w), path=SOCK_PATH)
    )
    try:
        os.chmod(SOCK_PATH, 0o600)
    except Exception:
        pass
    with open(PID_PATH, "w") as f:
        f.write(str(os.getpid()))

    def _stop(*_a):
        loop.call_soon_threadsafe(loop.stop)

    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGINT, _stop)

    idle_task = loop.create_task(_idle_watch(daemon))
    idle_task.add_done_callback(
        lambda t: loop.call_soon_threadsafe(loop.stop) if not t.cancelled() else None
    )
    try:
        loop.run_forever()
    finally:
        try:
            idle_task.cancel()
        except Exception:
            pass
        try:
            server.close()
            loop.run_until_complete(server.wait_closed())
        except Exception:
            pass
        try:
            loop.run_until_complete(daemon.drop_session())
        except Exception:
            pass
        for p in (SOCK_PATH, PID_PATH):
            try:
                os.unlink(p)
            except Exception:
                pass
    return 0


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "serve":
        sys.exit(serve())
    print("用法: python3 cdtk_daemon.py serve")
    sys.exit(2)
