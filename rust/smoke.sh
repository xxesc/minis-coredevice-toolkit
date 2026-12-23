#!/bin/sh
# smoke.sh — Rust 版 CDTK 的无设备冒烟自检
# 覆盖：多调用入口/11 个工具帮助、版本、不可逆操作安全闸门、daemon 生命周期。
# 不连接 iOS 设备，不读写真实配对记录；可在构建机或手机上安全执行。
#
# 用法:
#   sh rust/smoke.sh                       # 默认用 rust/target/release/cdtk，不存在则用 debug
#   CDTK_BIN=/usr/local/bin/cdtk sh rust/smoke.sh
set -u

SELF_DIR=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$SELF_DIR/.." && pwd)

if [ -n "${CDTK_BIN:-}" ]; then
  BIN="$CDTK_BIN"
elif [ -x "$SELF_DIR/target/release/cdtk" ]; then
  BIN="$SELF_DIR/target/release/cdtk"
elif [ -x "$SELF_DIR/target/debug/cdtk" ]; then
  BIN="$SELF_DIR/target/debug/cdtk"
else
  echo "smoke: 找不到 cdtk 二进制，请先运行: (cd rust && cargo build --release -j 1)" >&2
  exit 1
fi
[ -x "$BIN" ] || { echo "smoke: 不可执行: $BIN" >&2; exit 1; }

TMP=$(mktemp -d "${TMPDIR:-/tmp}/cdtk-smoke.XXXXXX") || exit 1
export CDTK_DAEMON_DIR="$TMP/daemon"
export CDTK_NO_DAEMON=1
DAEMON_STARTED=0
cleanup() {
  if [ "$DAEMON_STARTED" -eq 1 ]; then
    "$TMP/bin/cdtk-daemon" stop >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT INT TERM HUP

mkdir -p "$TMP/bin"
ln -s "$BIN" "$TMP/bin/cdtk"
for tool in cdtk-install cdtk-ctrl cdtk-profile cdtk-fs cdtk-diag cdtk-crash \
            cdtk-inspect cdtk-springboard cdtk-proc cdtk-doctor cdtk-daemon; do
  ln -s cdtk "$TMP/bin/$tool"
done

FAIL=0
PASS=0
OUT="$TMP/out.txt"
RC=0

run() {
  RC=0
  "$@" >"$OUT" 2>&1 || RC=$?
}

ok() { PASS=$((PASS + 1)); printf '%-52s %s\n' "$1" "ok"; }
bad() { FAIL=$((FAIL + 1)); printf '%-52s %s\n' "$1" "FAIL${2:+ ($2)}"; }

expect_rc() {
  name=$1; want=$2; shift 2
  run "$@"
  if [ "$RC" -eq "$want" ]; then ok "$name"; else bad "$name" "rc=$RC want=$want"; fi
}

expect_rc_contains() {
  name=$1; want=$2; pat=$3; shift 3
  run "$@"
  if [ "$RC" -eq "$want" ] && grep -Fq -- "$pat" "$OUT"; then
    ok "$name"
  else
    bad "$name" "rc=$RC want=$want"
    sed 's/^/    /' "$OUT" | head -6
  fi
}

# 1. 入口、版本与帮助
expect_rc_contains "help: cdtk --help" 0 "用法" "$TMP/bin/cdtk" --help
expect_rc_contains "version: cdtk -V" 0 "cdtk 2.0.0" "$TMP/bin/cdtk" -V
expect_rc "unknown tool -> 127" 127 "$TMP/bin/cdtk" does-not-exist

for tool in cdtk-install cdtk-ctrl cdtk-profile cdtk-fs cdtk-diag cdtk-crash \
            cdtk-inspect cdtk-springboard cdtk-proc cdtk-doctor cdtk-daemon; do
  run "$TMP/bin/$tool" --help
  if [ "$RC" -eq 0 ] && grep -Eq -- '用法|Usage|usage' "$OUT"; then
    ok "help: $tool"
  else
    bad "help: $tool" "rc=$RC"
  fi
done

# 不可逆操作的 --help 不应被闸门拦截
expect_rc_contains "help bypasses guard: cdtk-install uninstall --help" 0 "用法" \
  "$TMP/bin/cdtk-install" uninstall --help

# 2. 不可逆操作闸门：未设置 CDTK_CONFIRM 时 exit 9 且不触达设备
unset CDTK_CONFIRM 2>/dev/null || true
expect_rc_contains "guard: install uninstall" 9 "CDTK_CONFIRM=yes cdtk-install uninstall" \
  "$TMP/bin/cdtk-install" uninstall com.example.app
expect_rc "guard: fs app rm" 9 "$TMP/bin/cdtk-fs" app rm /tmp/nonexistent
expect_rc "guard: fs media rm" 9 "$TMP/bin/cdtk-fs" media rm /tmp/nonexistent
expect_rc_contains "guard: proc signal kill" 9 "CDTK_CONFIRM=yes cdtk-proc signal kill 123" \
  "$TMP/bin/cdtk-proc" signal 123 kill
expect_rc_contains "guard: proc signal term" 9 "CDTK_CONFIRM=yes cdtk-proc signal term 456" \
  "$TMP/bin/cdtk-proc" signal 456 term
expect_rc "guard: springboard apply" 9 "$TMP/bin/cdtk-springboard" apply "$TMP/layout.plist"

# 3. daemon 生命周期（临时目录，不碰真实 daemon）
run "$TMP/bin/cdtk-daemon" status
if [ "$RC" -eq 1 ]; then ok "daemon: initially stopped"; else bad "daemon: initially stopped" "rc=$RC"; fi

run "$TMP/bin/cdtk-daemon" start
if [ "$RC" -eq 0 ]; then DAEMON_STARTED=1; ok "daemon: start"; else bad "daemon: start" "rc=$RC"; fi

expect_rc_contains "daemon: status running" 0 "运行中" "$TMP/bin/cdtk-daemon" status

if [ -S "$CDTK_DAEMON_DIR/daemon.sock" ]; then
  mode=$(stat -c %a "$CDTK_DAEMON_DIR/daemon.sock" 2>/dev/null || echo "?")
  if [ "$mode" = "600" ]; then ok "daemon: socket permissions 0600"; else bad "daemon: socket permissions 0600" "mode=$mode"; fi
else
  bad "daemon: socket exists" "missing $CDTK_DAEMON_DIR/daemon.sock"
fi

# 经 daemon 代理执行一个不会触达设备的本地工具命令（diag 无配对文件时快速失败），
# 验证连接协议与命令计数。若构建机恰好有配对文件则跳过严格返回码检查。
run env CDTK_NO_DAEMON=0 "$TMP/bin/cdtk-diag" battery
if grep -Eq -- '未找到|No device|配对' "$OUT" || [ "$RC" -eq 1 ]; then
  ok "daemon: proxy request roundtrip"
else
  bad "daemon: proxy request roundtrip" "rc=$RC"
fi
run "$TMP/bin/cdtk-daemon" status
if [ "$RC" -eq 0 ] && grep -Eq '命令数=[1-9]' "$OUT"; then
  ok "daemon: proxy request counted"
else
  bad "daemon: proxy request counted" "$(head -1 "$OUT")"
fi

run "$TMP/bin/cdtk-daemon" stop
if [ "$RC" -eq 0 ]; then DAEMON_STARTED=0; ok "daemon: stop"; else bad "daemon: stop" "rc=$RC"; fi

i=0
stopped=0
while [ "$i" -lt 20 ]; do
  run "$TMP/bin/cdtk-daemon" status
  if [ "$RC" -eq 1 ]; then stopped=1; break; fi
  i=$((i + 1))
  sleep 0.2
done
if [ "$stopped" -eq 1 ]; then ok "daemon: stopped cleanly"; else bad "daemon: stopped cleanly" "still running"; fi

run env CDTK_RSD_HOST=127.0.0.1 CDTK_RSD_PORT=1 CDTK_RSD_SCAN_RANGE=2-3 CDTK_SCAN_BUDGET=1 CDTK_HANDSHAKE_TIMEOUT=1 "$TMP/bin/cdtk-doctor" --zh --no-sweep
# doctor 的端口/配对结果取决于运行环境；这里只要求它能在离线配置下快速跑完并输出诊断结构。
if grep -Eq -- 'CDTK|体检|诊断|配对' "$OUT"; then
  ok "doctor: runs offline"
else
  bad "doctor: runs offline" "rc=$RC"
fi

echo ""
echo "smoke: $PASS passed, $FAIL failed (bin: $BIN)"
[ "$FAIL" -eq 0 ]