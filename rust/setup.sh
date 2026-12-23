#!/bin/sh
# CDTK Rust 版安装脚本
# 目标环境: iPhone 本地 iSH / Alpine Linux (musl, aarch64 或 x86 模拟)
# 在设备上用单一多调用二进制替代 Python/Node 协议栈，安装后占用约 2MB 磁盘。
set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PREFIX="${PREFIX:-/usr/local}"
BIN_DIR="$PREFIX/bin"
LINK_MODE=0
TARGET_DIR="${CARGO_TARGET_DIR:-$SCRIPT_DIR/target}"
TOOLS="cdtk-install cdtk-ctrl cdtk-profile cdtk-fs cdtk-diag cdtk-crash cdtk-inspect cdtk-springboard cdtk-proc cdtk-doctor cdtk-daemon"

die() {
  echo "❌ $*" >&2
  exit 1
}

usage() {
  cat <<'EOF'
用法: sh setup.sh [--link]

  （默认）    构建 release 版并把单文件二进制安装到 /usr/local/bin/cdtk，
              同时注册 cdtk-* 符号链接（推荐）
  --link      不复制二进制，把 /usr/local/bin/cdtk 直接链接到构建产物
              （开发态：改代码后重新 cargo build 即生效）
  -h, --help  显示本帮助

环境变量:
  PREFIX=/usr/local           安装前缀（默认 /usr/local；bin 在 $PREFIX/bin）
  CARGO_TARGET_DIR=...        自定义 cargo target 目录
EOF
}

for arg in "$@"; do
  case "$arg" in
    --link) LINK_MODE=1 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; echo "❌ 未知参数: $arg" >&2; exit 2 ;;
  esac
done

export PATH="$HOME/.cargo/bin:/root/.cargo/bin:$PATH"

echo "🚀 开始构建并安装 CDTK (Rust 低内存版)..."

# 1. 目标平台是 Alpine/iSH 时，用 apk 补齐编译依赖（OpenSSL 开发头文件、pkg-config、C 链接器）。
if command -v apk >/dev/null 2>&1; then
  missing=""
  command -v pkg-config >/dev/null 2>&1 || missing="$missing pkgconf"
  [ -f /usr/include/openssl/ssl.h ] || missing="$missing openssl-dev"
  command -v cc >/dev/null 2>&1 || missing="$missing build-base"
  command -v cargo >/dev/null 2>&1 || missing="$missing cargo"
  if [ -n "$missing" ]; then
    echo "📦 安装 Alpine 编译依赖:$missing"
    # cargo 包在 Alpine 上体积较大且首次需解包；仅缺失时安装。
    # shellcheck disable=SC2086
    apk add --no-cache $missing || die "apk add 失败。请手动安装:$missing"
  fi
else
  echo "ℹ️  未检测到 apk（非 Alpine/iSH 环境），假定系统已自备 cargo、pkg-config、OpenSSL 头文件与 C 链接器。"
fi

command -v cargo >/dev/null 2>&1 || die "未找到 cargo。请先安装 Rust 工具链（iSH/Alpine 可试: apk add cargo），或参考 https://rustup.rs"

# 依赖 crate（plist 1.11 / tokio 1.55）要求 Rust >= 1.88。
RUST_VER="$(rustc --version 2>/dev/null | awk '{print $2}')"
RUST_MAJOR="$(printf '%s' "$RUST_VER" | cut -d. -f1)"
RUST_MINOR="$(printf '%s' "$RUST_VER" | cut -d. -f2)"
if [ -z "$RUST_VER" ] || [ "$RUST_MAJOR" -lt 1 ] 2>/dev/null ||    { [ "$RUST_MAJOR" -eq 1 ] && [ "$RUST_MINOR" -lt 88 ]; } 2>/dev/null; then
  die "检测到 Rust ${RUST_VER:-未知}，版本过旧；需要 Rust >= 1.88（请 apk upgrade 或安装新版工具链）"
fi

# 2. 构建。单任务编译降低 iSH 峰值内存；release profile 已启用 opt-level=z + LTO + strip。
echo "⚙️  构建 release 二进制 (cargo build --release -j 1，首次需数分钟)..."
if ! (cd "$SCRIPT_DIR" && cargo build --release -j 1); then
  die "cargo 构建失败。若为内存不足，请关闭其他 App 后重试；若缺 OpenSSL 头文件，请确认已安装 openssl-dev/pkgconf/build-base。"
fi

BUILT="$TARGET_DIR/release/cdtk"
[ -x "$BUILT" ] || die "未找到构建产物: $BUILT"
SIZE="$(ls -lh "$BUILT" | awk '{print $5}')"

# 3. 安装单文件二进制 + busybox 风格多调用符号链接。
echo "🔧 安装命令到 $BIN_DIR ..."
mkdir -p "$BIN_DIR"

if [ "$LINK_MODE" -eq 1 ]; then
  ln -sf "$BUILT" "$BIN_DIR/cdtk"
else
  install -m 755 "$BUILT" "$BIN_DIR/cdtk"
fi

for tool in $TOOLS; do
  ln -sf cdtk "$BIN_DIR/$tool"
done

# 4. 配对目录（与原 Python 版保持一致，仅建空目录）。
mkdir -p /root/.cdtk/pairing 2>/dev/null && chmod 700 /root/.cdtk/pairing 2>/dev/null || true

# 5. 可选依赖提示。
if ! command -v zsign >/dev/null 2>&1; then
  echo "ℹ️  未检测到 zsign（仅 cdtk-install 本地重签名功能需要，可选）"
fi

echo ""
echo "✨ 安装完成：$BIN_DIR/cdtk ($SIZE)"
echo "   11 个兼容命令:"
for tool in $TOOLS; do
  echo "   • $BIN_DIR/$tool"
done
echo ""
echo "   1. 在 Surge 中启用 10.7.0.1 本地回环或 WireGuard 中继"
echo "   2. 将 pairing record 放入 /root/.cdtk/pairing/（chmod 600）"
echo "   3. 运行 cdtk-doctor 体检（中文加 --zh）"