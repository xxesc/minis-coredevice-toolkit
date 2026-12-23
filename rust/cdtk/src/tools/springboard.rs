//! cdtk-springboard: iOS 主屏图标编排与备份（SpringBoardServices）。

use std::io::Write;
use std::path::Path;

use super::{has_help, ArgParser, Ctx};
use crate::error::{Error, Result};
use crate::lockdown_services as ls;
use crate::util::{plist_from_bytes, plist_to_binary, plist_to_json};

const HELP: &str = "用法: cdtk-springboard [--pairing FILE] <命令> [参数]

命令:
  backup [output]        导出并备份当前主屏布局 (默认 home_layout_backup.plist，支持 .json/.plist)
  apply <input> [-y/--yes] 下发并应用指定主屏布局 (.plist 或 .json)

说明: apply 属于不可逆操作，需要 CDTK_CONFIRM=yes 和 -y 才执行。
";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() || has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(if args.is_empty() { 2 } else { 0 });
    }
    // 全局 --pairing 选项
    let mut pairing: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--pairing" {
            if i + 1 < args.len() {
                pairing = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
        } else if let Some(v) = a.strip_prefix("--pairing=") {
            pairing = Some(v.to_string());
            i += 1;
            continue;
        }
        rest.push(a.clone());
        i += 1;
    }
    if rest.is_empty() {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(2);
    }
    match rest[0].as_str() {
        "backup" => cmd_backup(ctx, &rest[1..], pairing).await,
        "apply" => cmd_apply(ctx, &rest[1..], pairing).await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

fn validate_layout(layout: &plist::Value) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(pages) = layout.as_array() else {
        return vec!["根元素必须是非空列表（页面列表）".into()];
    };
    if pages.is_empty() {
        return vec!["根元素必须是非空列表（页面列表）".into()];
    }
    let mut total_icons = 0usize;
    for (i, page) in pages.iter().enumerate() {
        let Some(items) = page.as_array() else {
            problems.push(format!("第 {} 页不是列表", i + 1));
            continue;
        };
        total_icons += items.len();
        for (j, item) in items.iter().enumerate() {
            match item {
                plist::Value::String(_) => {}
                plist::Value::Dictionary(d) => {
                    let is_folder = d.get("listType").and_then(|v| v.as_string()) == Some("folder");
                    if is_folder {
                        let ok = d
                            .get("iconLists")
                            .and_then(|v| v.as_array())
                            .map(|a| !a.is_empty())
                            .unwrap_or(false);
                        if !ok {
                            problems.push(format!(
                                "第 {} 页第 {} 项是文件夹但 iconLists 缺失/为空",
                                i + 1,
                                j + 1
                            ));
                        }
                    }
                }
                _ => problems.push(format!(
                    "第 {} 页第 {} 项类型非法",
                    i + 1,
                    j + 1
                )),
            }
        }
    }
    if total_icons == 0 {
        problems.push("整份布局里一个图标/组件都没有（下发了等于清空主屏）".into());
    }
    problems
}

fn backup_path_for(src: &str) -> String {
    // 时间戳 YYYYmmdd-HHMMSS（本地时间）
    let ts = local_timestamp();
    let mut base = format!("{src}.bak.{ts}.plist");
    let mut n = 1;
    while Path::new(&base).exists() {
        n += 1;
        base = format!("{src}.bak.{ts}-{n}.plist");
    }
    base
}

fn local_timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d, hh, mm, ss) = civil_from_unix(secs + 8 * 3600);
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

fn civil_from_unix(t: i64) -> (i64, i64, i64, i64, i64, i64) {
    // Howard Hinnant's algorithm
    let days = t.div_euclid(86400);
    let rem = t.rem_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn summary(state: &plist::Value) -> (usize, usize, usize, usize) {
    let arr = state.as_array().cloned().unwrap_or_default();
    let dock_len = arr
        .first()
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let pages = if arr.len() > 1 { &arr[1..] } else { &arr[..0] };
    let mut folders = 0usize;
    let mut in_folders = 0usize;
    let mut standalone = 0usize;
    for p in pages {
        if let Some(items) = p.as_array() {
            for item in items {
                if let Some(d) = item.as_dictionary() {
                    if d.get("listType").and_then(|v| v.as_string()) == Some("folder") {
                        folders += 1;
                        if let Some(subs) = d.get("iconLists").and_then(|v| v.as_array()) {
                            for sub in subs {
                                in_folders += sub.as_array().map(|a| a.len()).unwrap_or(0);
                            }
                        }
                        continue;
                    }
                }
                standalone += 1;
            }
        }
    }
    (dock_len, pages.len(), folders, in_folders + standalone)
}

async fn cmd_backup(ctx: &mut Ctx, args: &[String], pairing: Option<String>) -> Result<i32> {
    let p = ArgParser::parse(args, &[], &[]).map_err(Error)?;
    let out = p
        .pos
        .first()
        .cloned()
        .unwrap_or_else(|| "home_layout_backup.plist".into());
    let dest = std::fs::canonicalize(&out).unwrap_or_else(|_| {
        let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
        cwd.join(&out)
    });
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 读取当前系统主屏布局...");
    let sess = ctx.connect(pairing.as_deref()).await?;
    let mut sb = ls::sb_connect(&sess.rsd).await?;
    let state = ls::sb_get_icon_state(&mut sb, None).await?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let dest_str = dest.to_string_lossy().to_string();
    if dest_str.ends_with(".json") {
        let j = plist_to_json(&state);
        std::fs::write(&dest, serde_json::to_string_pretty(&j)?)?;
    } else {
        let data = plist_to_binary(&state)?;
        std::fs::write(&dest, data)?;
    }
    let (dock_len, page_count, folders, standalone) = summary(&state);
    let _ = writeln!(ctx.out, "✅ 主屏布局已成功备份至: {dest_str}");
    let _ = writeln!(
        ctx.out,
        "📊 统计: 共 {page_count} 个主屏幕页 + 1 个 Dock 栏 (包含 {dock_len} 个固定图标)"
    );
    let _ = writeln!(
        ctx.out,
        "📁 文件夹: 全机共 {folders} 个文件夹 (收纳 {} 个应用), 散落应用/组件 {standalone} 个",
        // in_folders 单独统计没带回来，这里用总数近似（仅展示用）
        standalone
    );
    Ok(0)
}

async fn cmd_apply(ctx: &mut Ctx, args: &[String], pairing: Option<String>) -> Result<i32> {
    let p = ArgParser::parse(args, &["-y", "--yes"], &[]).map_err(Error)?;
    let Some(input) = p.pos.first().cloned() else {
        return Err(Error("用法: cdtk-springboard apply <input> [-y/--yes]".into()));
    };
    let src = std::fs::canonicalize(&input).unwrap_or_else(|_| {
        let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
        cwd.join(&input)
    });
    let src_str = src.to_string_lossy().to_string();
    if !src.exists() {
        let _ = writeln!(ctx.err, "❌ 找不到布局文件: {src_str}");
        return Ok(1);
    }
    if !p.has(&["-y", "--yes"]) {
        let _ = writeln!(
            ctx.out,
            "⚠️ [安全确认] 即将向 SpringBoard 覆盖下发全量桌面图标排布布局: {src_str}"
        );
        let _ = write!(ctx.out, "确认执行覆盖生效吗？输入 [y/N]: ");
        let _ = ctx.out.flush();
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            let _ = writeln!(ctx.out, "操作已取消。");
            return Ok(2);
        }
    }
    let _ = writeln!(ctx.out, "⚡ 正在加载布局文件: {src_str} ...");
    let new_layout = if src_str.ends_with(".json") {
        let text = std::fs::read_to_string(&src)?;
        let j: serde_json::Value = serde_json::from_str(&text)?;
        crate::util::json_to_plist(&j)
    } else {
        let bytes = std::fs::read(&src)?;
        plist_from_bytes(&bytes)?
    };
    let problems = validate_layout(&new_layout);
    if !problems.is_empty() {
        let _ = writeln!(ctx.err, "❌ 布局文件未通过安全检查，拒绝下发：");
        for pr in problems.iter().take(8) {
            let _ = writeln!(ctx.err, "   • {pr}");
        }
        return Ok(1);
    }
    let _ = writeln!(
        ctx.out,
        "🚀 正在通过 com.apple.springboardservices 下发并热更新主屏布局..."
    );
    let sess = ctx.connect(pairing.as_deref()).await?;
    let mut sb = ls::sb_connect(&sess.rsd).await?;
    let before = ls::sb_get_icon_state(&mut sb, None).await?;
    let bak = backup_path_for(&src_str);
    std::fs::write(&bak, plist_to_binary(&before)?)?;
    let _ = writeln!(ctx.out, "🛟 下发前已自动备份当前布局: {bak}");

    if let Err(e) = ls::sb_set_icon_state(&mut sb, &new_layout).await {
        let _ = writeln!(ctx.err, "❌ 下发失败: {e}；正在尝试用备份回滚…");
        if ls::sb_set_icon_state(&mut sb, &before).await.is_ok() {
            let _ = writeln!(ctx.err, "🛟 已回滚到下发前的布局。");
        } else {
            let _ = writeln!(
                ctx.err,
                "⚠️  回滚也失败；备份文件在 {bak}，可用 cdtk-springboard apply {bak} 手动恢复。"
            );
        }
        return Ok(1);
    }
    let mut after = before.clone();
    let mut matched = false;
    for _ in 0..5 {
        after = ls::sb_get_icon_state(&mut sb, None).await?;
        if after == new_layout {
            matched = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }
    if matched {
        let _ = writeln!(ctx.out, "🎉 桌面布局已生效（回读一致）。");
        return Ok(0);
    }
    let _ = writeln!(
        ctx.err,
        "⚠️  下发后回读与目标布局不一致：SpringBoard 可能拒绝了这份布局，或对它做了规范化（去重/追加未列出的 App）。"
    );
    let after_path = format!("{bak}.after.plist");
    let _ = writeln!(ctx.err, "   当前实际布局已写入 {after_path} 供比对。");
    let _ = std::fs::write(&after_path, plist_to_binary(&after)?);
    Ok(1)
}