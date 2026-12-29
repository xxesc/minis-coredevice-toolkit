#!/usr/bin/env python3
"""cdtk_boot — cdtk-* CLI 共享的启动样板。

原先每个 CLI 都抄一遍同一段东西：daemon 代理、延迟导入表、__main__ 兜底、
不可逆操作的 guard 闸门。九份副本里已经有两份走样了（cdtk-proc 的 __main__
没有兜底、cdtk-doctor 根本不进 daemon），所以抽到这里，只留一份。

放进 site-packages 后与 coredevice_session.py 同目录，CLI 直接 import 即可；
源码目录里跑（未安装）时退回同目录查找。
"""
import importlib
import os
import sys

_HERE = os.path.dirname(os.path.realpath(__file__))


def _ensure_importable():
    """源码目录直接运行时，site-packages 里还没装 cdtk_boot。"""
    if _HERE not in sys.path:
        sys.path.insert(0, _HERE)


def proxy_to_daemon(tool=None):
    """守护进程在跑就把这次调用交出去（省掉每条命令 10–20s 的导入 + 3s 握手）。"""
    try:
        import cdtk_daemon_client as cdc
    except ImportError:
        _ensure_importable()
        try:
            import cdtk_daemon_client as cdc
        except ImportError:
            return
    cdc.proxy_if_running(tool or (os.path.basename(sys.argv[0]) or "cdtk"))


def load_lazy(spec, target=None):
    """按需导入重依赖：spec = {名字: (模块路径, 属性名)}。

    coredevice_session / pymobiledevice3 的导入链很重（tunnel_service →
    questionary / prompt_toolkit / requests / qh3 …），在 iSH 上要十几秒。
    这些名字只在真正执行命令时才用得到，所以改成用到时才导入：
    --help、参数错误等路径不再为无关依赖买单。

    名字要注入**调用方**的模块命名空间，否则调用方里的 CoreDeviceSession 仍是未定义。
    target 省略时用调用者的 globals()。
    """
    g = target if target is not None else sys._getframe(1).f_globals
    for name, (mod_name, attr) in spec.items():
        if name not in g:
            g[name] = getattr(importlib.import_module(mod_name), attr)


def guard(tool, argv=None):
    """不可逆操作必须先经人工确认（CDTK_CONFIRM=yes）。"""
    try:
        from cdtk_guard import enforce
    except ImportError:
        _ensure_importable()
        from cdtk_guard import enforce
    enforce(tool, argv if argv is not None else sys.argv[1:])


def run(main_fn):
    """__main__ 兜底：把异常变成一行 ❌ 而不是裸 traceback。"""
    try:
        main_fn()
    except SystemExit:
        raise
    except KeyboardInterrupt:
        sys.exit(130)
    except Exception as e:
        print(f"❌ {e}", file=sys.stderr)
        sys.exit(1)
