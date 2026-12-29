#!/bin/sh
# sync-skill.sh — 把仓库 src/ 同步到 Minis 技能目录的 scripts/
#
# 技能目录的 scripts/ 是仓库 src/ 的镜像，两边必须同源，否则文档说的和
# 代码做的会漂移（以前 skills/coredevice-toolkit/scripts 是个 14 字节的
# 文件，内容是 "/root/cdtk/src" —— 一个根本不存在的路径）。
#
# 用法:
#   sh sync-skill.sh          # 仓库 → 技能（默认）
#   sh sync-skill.sh --check  # 只检查是否一致，不写入
set -eu

REPO="$(cd "$(dirname "$0")" && pwd)"
SKILL="${CDTK_SKILL_DIR:-/var/minis/skills/coredevice-toolkit}"
DEST="$SKILL/scripts"

[ -d "$SKILL" ] || { echo "❌ 技能目录不存在: $SKILL"; exit 1; }
[ -d "$REPO/src" ] || { echo "❌ 仓库 src/ 不存在: $REPO/src"; exit 1; }

# 要同步的文件：11 个 CLI + 共享模块 + 依赖清单 + 安装脚本
FILES="cdtk-crash cdtk-ctrl cdtk-daemon cdtk-diag cdtk-doctor cdtk-fs cdtk-inspect cdtk-install cdtk-proc cdtk-profile cdtk-springboard cdtk_boot.py cdtk_daemon.py cdtk_daemon_client.py cdtk_guard.py coredevice_session.py tls_psk_proxy.js setup.sh requirements.txt requirements-optional.txt"

CHECK_ONLY=0
[ "${1:-}" = "--check" ] && CHECK_ONLY=1

mkdir -p "$DEST"
diff_count=0

for f in $FILES; do
    src="$REPO/src/$f"
    [ -f "$src" ] || { echo "❌ 仓库缺文件: src/$f"; exit 1; }
    dst="$DEST/$f"
    if [ ! -f "$dst" ]; then
        echo "缺失: $f"
        diff_count=$((diff_count + 1))
        [ $CHECK_ONLY -eq 0 ] && { cp "$src" "$dst"; chmod +x "$dst" 2>/dev/null || true; echo "  → 已复制"; }
        continue
    fi
    if ! cmp -s "$src" "$dst"; then
        echo "不同: $f"
        diff_count=$((diff_count + 1))
        [ $CHECK_ONLY -eq 0 ] && { cp "$src" "$dst"; chmod +x "$dst" 2>/dev/null || true; echo "  → 已更新"; }
    fi
done

# 技能目录里不该有的残留（已从仓库删除的东西）
for stale in cdtk_settle.py cdtk_frames.py cdtk-tool; do
    if [ -e "$DEST/$stale" ]; then
        echo "残留: $stale（仓库已删除）"
        diff_count=$((diff_count + 1))
        [ $CHECK_ONLY -eq 0 ] && rm -f "$DEST/$stale" && echo "  → 已删除"
    fi
done

if [ $CHECK_ONLY -eq 1 ]; then
    [ $diff_count -eq 0 ] && echo "✅ 技能目录与仓库一致" || { echo "⚠️  $diff_count 处不一致"; exit 1; }
else
    echo "✅ 同步完成（$diff_count 处变更）"
fi
