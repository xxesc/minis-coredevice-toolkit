#!/bin/sh
# CoreDevice RSD 工具链安装脚本 (cdtk)
# 目标环境: iOS + iSH/Alpine Linux
set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REQ_FILE="$SCRIPT_DIR/requirements.txt"
LINK_MODE=0

die() {
  echo "❌ $*" >&2
  exit 1
}

usage() {
  cat <<'EOF'
用法: sh setup.sh [--link]

  （无参数）  复制 CLI 到 /usr/local/bin（默认，安装态推荐：CLI 与库一起更新）
  --link     用符号链接注册 CLI（开发态：改源码立即生效，但库副本不会自动更新）
  -h, --help 显示本帮助
EOF
}

for arg in "$@"; do
  case "$arg" in
    --link) LINK_MODE=1 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; echo "❌ 未知参数: $arg" >&2; exit 2 ;;
  esac
done

echo "🚀 开始安装 CoreDevice RSD 工具链 (coredevice-toolkit / cdtk)..."

# 1. 系统依赖。command -v 是 POSIX，which 在部分精简环境不存在。
echo "📦 检查系统依赖 (Python3)..."
if ! command -v python3 >/dev/null 2>&1; then
  apk add python3 py3-pip
fi
# Alpine 的 python3 包不带 pip：python3 已存在时上面那段不会执行，pip 仍然是缺的
# （实测 iSH 全新 rootfs：python3 3.12 在，`python3 -m pip` 报 No module named pip）
python3 -m pip --version >/dev/null 2>&1 || apk add py3-pip
# Node.js 只在没有 Rust 版桥 (cdtk-relay) 时作为回退才需要
if [ ! -x "$SCRIPT_DIR/cdtk-relay" ] && ! command -v cdtk-relay >/dev/null 2>&1; then
  if ! command -v node >/dev/null 2>&1; then
    echo "📦 安装 Node.js (TLS-PSK 桥回退用；可选安装 cargo 以使用更轻量的 cdtk-relay)"
    apk add nodejs
  fi
fi
if ! command -v rcodesign >/dev/null 2>&1 && [ ! -x /usr/local/bin/rcodesign ]; then
  echo "ℹ️  未检测到 rcodesign（仅 cdtk-install 的本地重签名功能需要，可选）"
fi

# 2. Alpine 预编译二进制包：避免在设备上编译 cryptography。
echo "📦 安装 Alpine 预编译支持库..."
apk add py3-cryptography py3-requests py3-psutil py3-tqdm \
  py3-wsproto py3-hyperframe py3-packaging >/dev/null 2>&1 || true

# 3. Python 依赖。pip 统一走 python3 -m pip，避免 pip 指向其它解释器。
SP_DIR="$(python3 -c 'import site; print(site.getsitepackages()[0])')"
[ -w "$SP_DIR" ] || die "Python site-packages 不可写: $SP_DIR"

PIP="python3 -m pip"
PIP_FLAGS="--no-cache-dir"
if $PIP install --help 2>/dev/null | grep -q -- "--break-system-packages"; then
  # Alpine 3.19+ / Python 3.12 起默认 PEP 668 (externally-managed)
  PIP_FLAGS="$PIP_FLAGS --break-system-packages"
fi

echo "⚡ 安装 pymobiledevice3 (--no-deps，跳过 sslpsk-pmd3 编译)..."
$PIP install $PIP_FLAGS --no-deps "pymobiledevice3>=11.34.0,<12"

if [ -f "$REQ_FILE" ]; then
  echo "⚡ 安装协议栈依赖..."
  # 可选包失败不阻塞，最后由导入自检判定核心是否就绪。
  $PIP install $PIP_FLAGS -r "$REQ_FILE" || \
    echo "⚠️  部分可选依赖安装失败，继续执行核心自检"
else
  echo "⚠️  未找到 requirements.txt，跳过依赖清单"
fi

# 4. 协议栈自检。缺核心模块就明确失败，不带着坏环境继续。
echo "🔍 验证 UserspaceTun / DialPlane 协议栈..."
python3 - <<'PY'
import sys
try:
    from pymobiledevice3.remote.userspace_tunnel import UserspaceTun, UserspaceDialPlane
    import pmd_pytcp
    import cryptography
except ImportError as e:
    print(f"  ❌ 协议栈依赖不完整: {e}", file=sys.stderr)
    print("  请确认 pymobiledevice3>=11.34.0、pmd-pytcp、cryptography 已安装。", file=sys.stderr)
    sys.exit(1)
print("  ✅ 用户态纯 Python 网络栈就绪")
PY

# 5. 安装共享库和 Node 桥接脚本。
#    注意：两者必须同目录。coredevice_session.py 通过 __file__ 查找 tls_psk_proxy.js，
#    而通过 /usr/local/bin 符号链接调用时，Python 会从 site-packages 导入复制后的副本。
echo "📁 安装核心库到 $SP_DIR"
cp -f "$SCRIPT_DIR/coredevice_session.py" "$SP_DIR/"
cp -f "$SCRIPT_DIR/tls_psk_proxy.js" "$SP_DIR/"
# CLI 共享启动样板（daemon 代理 / 延迟导入 / guard 闸门 / __main__ 兜底）
cp -f "$SCRIPT_DIR/cdtk_boot.py" "$SP_DIR/"
# 不可逆操作闸门（cdtk-install/cdtk-fs/cdtk-proc/cdtk-springboard 共用）
cp -f "$SCRIPT_DIR/cdtk_guard.py" "$SP_DIR/"
# 守护进程（可选）：常驻复用隧道，避免每条命令重付握手/导入成本
cp -f "$SCRIPT_DIR/cdtk_daemon.py" "$SP_DIR/"
cp -f "$SCRIPT_DIR/cdtk_daemon_client.py" "$SP_DIR/"
# 预编译字节码：iSH 是 x86 模拟，解析 .py 很慢，预编译可省掉每次启动的解析时间
python3 -m compileall -q "$SP_DIR/coredevice_session.py" "$SP_DIR/cdtk_boot.py" >/dev/null 2>&1 || true

# 5b. TLS-PSK 桥：优先 Rust 版 cdtk-relay（无 Node 依赖，常驻 ~10MB vs Node ~650MB）。
#     有预编译二进制就直接装；否则在装了 cargo 的环境里现场构建；都没有则回退 Node 脚本。
RELAY_SRC="$SCRIPT_DIR/rust/cdtk-relay"
if [ -x "$SCRIPT_DIR/cdtk-relay" ]; then
  install -m 755 "$SCRIPT_DIR/cdtk-relay" /usr/local/bin/cdtk-relay
  echo "✅ 已安装 Rust TLS-PSK 桥: /usr/local/bin/cdtk-relay"
elif [ -x /usr/local/bin/cdtk-relay ] && [ -d "$RELAY_SRC" ] && \
     [ -z "$(find "$RELAY_SRC/src" "$RELAY_SRC/Cargo.toml" -newer /usr/local/bin/cdtk-relay 2>/dev/null)" ]; then
  # 已装且源码没更新：重跑 setup.sh 不再白等一次 15–20 分钟的编译
  echo "✅ Rust TLS-PSK 桥已是最新，跳过编译: /usr/local/bin/cdtk-relay"
elif [ -d "$RELAY_SRC" ] && command -v cargo >/dev/null 2>&1; then
  echo "⚙️  构建 Rust TLS-PSK 桥 (cargo build --release -j 1，首次约 15–20 分钟，可 Ctrl-C 跳过改用 Node 回退)..."
  (cd "$RELAY_SRC" && cargo build --release -j 1) && \
    install -m 755 "$RELAY_SRC/target/release/cdtk-relay" /usr/local/bin/cdtk-relay && \
    echo "✅ 已安装 Rust TLS-PSK 桥: /usr/local/bin/cdtk-relay"
fi
if [ ! -x /usr/local/bin/cdtk-relay ]; then
  echo "ℹ️  未安装 cdtk-relay，将使用 Node.js 版 tls_psk_proxy.js 回退"
fi

# 6. 注册 CLI。
echo "🔧 注册全局 CLI 命令 (cdtk-*)..."
mkdir -p /usr/local/bin
for tool in cdtk-install cdtk-ctrl cdtk-profile cdtk-fs cdtk-diag cdtk-crash cdtk-inspect cdtk-springboard cdtk-proc cdtk-doctor cdtk-daemon; do
  if [ -f "$SCRIPT_DIR/$tool" ]; then
    chmod +x "$SCRIPT_DIR/$tool"
    if [ "$LINK_MODE" -eq 1 ]; then
      ln -sf "$SCRIPT_DIR/$tool" "/usr/local/bin/$tool"
    else
      cp -f "$SCRIPT_DIR/$tool" "/usr/local/bin/$tool"
      chmod +x "/usr/local/bin/$tool"
    fi
    echo "  • /usr/local/bin/$tool"
  fi
done

echo ""
echo "✨ 安装完成。"
echo "   1. 打通 10.7.0.1 本地回环"
mkdir -p /root/.cdtk/pairing 2>/dev/null && chmod 700 /root/.cdtk/pairing 2>/dev/null
echo "   2. 将 pairing record 放入 /root/.cdtk/pairing/（chmod 600；共享目录不推荐）"
command -v apple-notification >/dev/null || echo "   ℹ️ cdtk-ctrl launch 的操作横幅通知需要 Minis 的 apple-notification，本机未找到（可选）"
echo "   3. 运行 cdtk-doctor 体检"
