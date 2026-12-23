//! cdtk-crash: 系统崩溃与诊断日志 (.ips) 透视（CrashReports AFC 服务）。

use std::io::Write;
use std::path::Path;

use super::{has_help, ArgParser, Ctx};
use crate::afc::Afc;
use crate::error::{Error, Result};
use crate::lockdown_services as ls;
use crate::rsd::Rsd;

const HELP: &str = "用法: cdtk-crash <命令> [参数]

命令:
  list [-n/--limit N] [-f/--filter 关键词]   列出系统崩溃/诊断日志 (默认 15 条)
  view <filename>                            结构化查看崩溃日志
  pull [filename] [output]                   导出原始崩溃日志到本地
  latest [app] [-s/--save]                   一键解析最近一次崩溃
";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() || has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(if args.is_empty() { 2 } else { 0 });
    }
    match args[0].as_str() {
        "list" => cmd_list(ctx, &args[1..]).await,
        "view" => cmd_view(ctx, &args[1..]).await,
        "pull" => cmd_pull(ctx, &args[1..]).await,
        "latest" => cmd_latest(ctx, &args[1..]).await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

async fn open_crash_afc(rsd: &Rsd) -> Result<Afc> {
    let svc = rsd.start_lockdown_service(ls::CRASH_COPY_RSD_SERVICE).await?;
    Ok(Afc::new(svc))
}

fn join_path(folder: &str, name: &str) -> String {
    if name.starts_with('/') {
        name.to_string()
    } else if folder == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", folder.trim_end_matches('/'), name)
    }
}

fn base_name(p: &str) -> String {
    p.trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_string()
}

fn dir_name(p: &str) -> String {
    match p.rsplit_once('/') {
        Some(("", _)) => "/".into(),
        Some((d, _)) => d.to_string(),
        None => "".into(),
    }
}

fn extract_crash_timestamp(path: &str) -> String {
    // 找 YYYY-MM-DD-HHMMSS 片段
    let b = path.as_bytes();
    let mut i = 0;
    while i + 19 <= b.len() {
        let seg = &path[i..i + 19];
        let ok = seg.as_bytes()[4] == b'-'
            && seg.as_bytes()[7] == b'-'
            && seg.as_bytes()[10] == b'-'
            && seg.chars().enumerate().all(|(k, c)| {
                if k == 4 || k == 7 || k == 10 {
                    true
                } else {
                    c.is_ascii_digit()
                }
            });
        if ok {
            return seg.to_string();
        }
        i += 1;
    }
    String::new()
}

async fn scan_all_crash_reports(afc: &mut Afc) -> Result<Vec<String>> {
    let root = afc
        .listdir("/")
        .await
        .map_err(|e| Error(format!("无法列出设备崩溃日志根目录（隧道或权限问题）: {e}")))?;
    let mut folders = vec!["/".to_string()];
    for e in &root {
        if e.contains(".ips") {
            continue;
        }
        let d = if e.starts_with('/') { e.clone() } else { format!("/{e}") };
        if !folders.contains(&d) {
            folders.push(d);
        }
    }
    if !folders.contains(&"/Retired".to_string()) {
        folders.push("/Retired".into());
    }
    let mut all = Vec::new();
    for folder in &folders {
        let Ok(entries) = afc.listdir(folder).await else { continue };
        for e in entries {
            if !e.contains(".ips") {
                continue;
            }
            all.push(join_path(folder, &e));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut unique: Vec<String> = Vec::new();
    for f in all {
        if seen.insert(f.clone()) {
            unique.push(f);
        }
    }
    unique.sort_by(|a, b| extract_crash_timestamp(b).cmp(&extract_crash_timestamp(a)));
    Ok(unique)
}

fn build_candidates(scanned: &[String], name: &str) -> Vec<String> {
    let name = name.trim();
    if name.is_empty() {
        return Vec::new();
    }
    let base = base_name(name);
    let mut out: Vec<String> = Vec::new();
    let push = |p: String, out: &mut Vec<String>| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    if name.starts_with('/') {
        push(name.to_string(), &mut out);
    }
    let mut exact: Vec<&String> = scanned.iter().filter(|p| base_name(p) == base).collect();
    exact.sort_by_key(|p| {
        let d = dir_name(p);
        if d.is_empty() || d == "/" {
            0
        } else {
            1
        }
    });
    for p in exact {
        push(p.clone(), &mut out);
    }
    let lower = base.to_lowercase();
    for p in scanned {
        if !base.is_empty() && base_name(p).to_lowercase().contains(&lower) {
            push(p.clone(), &mut out);
        }
    }
    push(format!("/{base}"), &mut out);
    out
}

async fn read_report_content(afc: &mut Afc, name: &str) -> Result<(String, Vec<u8>)> {
    let scanned = scan_all_crash_reports(afc).await?;
    let mut last_err: Option<String> = None;
    for cand in build_candidates(&scanned, name) {
        match afc.get_file_contents(&cand).await {
            Ok(data) => return Ok((cand, data)),
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    let hint = last_err
        .as_deref()
        .filter(|e| e.contains("OBJECT_NOT_FOUND"))
        .map(|_| "\n💡 该文件可能已被系统清理，用 cdtk-crash list 查看当前可用日志。")
        .unwrap_or("");
    Err(Error(format!(
        "未找到日志 {name:?}: {}{hint}",
        last_err.unwrap_or_default()
    )))
}

async fn cmd_list(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &[], &["-n", "--limit", "-f", "--filter"]).map_err(Error)?;
    let limit: i64 = p
        .get(&["-n", "--limit"])
        .and_then(|s| s.parse().ok())
        .unwrap_or(15);
    let filter = p.get(&["-f", "--filter"]).map(|s| s.to_lowercase());
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 扫描系统崩溃与诊断日志...");
    let sess = ctx.connect(None).await?;
    let mut afc = open_crash_afc(&sess.rsd).await?;
    let mut files = scan_all_crash_reports(&mut afc).await?;
    if let Some(kw) = &filter {
        files.retain(|f| f.to_lowercase().contains(kw));
    }
    let total = files.len();
    let shown: Vec<&String> = files.iter().take(limit.max(0) as usize).collect();
    let _ = writeln!(
        ctx.out,
        "\n📋 发现 {total} 份系统崩溃日志 (显示最近 {} 份):",
        shown.len()
    );
    let _ = writeln!(ctx.out, "{}", "─".repeat(76));
    let _ = writeln!(ctx.out, " {:<4} {:<16} 日志文件名", "序号", "类型");
    let _ = writeln!(ctx.out, "{}", "─".repeat(76));
    for (i, f) in shown.iter().enumerate() {
        let name = base_name(f);
        let t = if name.contains("JetsamEvent") {
            "Jetsam(内存超限)"
        } else if name.contains("diskwrites") {
            "DiskWrite(写盘超限)"
        } else if name.contains("UIKit-runloop") {
            "Hang(主线程卡顿)"
        } else if name.contains("Crash") || name.contains(".ips") {
            "Crash(崩溃)"
        } else {
            "Event"
        };
        let _ = writeln!(ctx.out, " {:<4} {:<16} {}", i + 1, t, name);
    }
    let _ = writeln!(ctx.out, "{}", "─".repeat(76));
    let _ = writeln!(ctx.out, "💡 查看详情: cdtk-crash view <文件名>  或  导出: cdtk-crash pull <文件名>");
    let _ = writeln!(ctx.out, "💡 一键透视: cdtk-crash latest [-s/--save]\n");
    Ok(0)
}

async fn cmd_view(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let Some(filename) = args.first() else {
        return Err(Error("用法: cdtk-crash view <filename>".into()));
    };
    let _ = writeln!(ctx.out, "⚡ 正在拉取并解析崩溃日志: {filename}...");
    let sess = ctx.connect(None).await?;
    let mut afc = open_crash_afc(&sess.rsd).await?;
    let (path, content) = match read_report_content(&mut afc, filename).await {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(ctx.out, "❌ 读取崩溃日志失败: {e}");
            return Ok(1);
        }
    };
    if path != filename.trim() {
        let _ = writeln!(ctx.out, "📎 实际路径: {path}");
    }
    parse_and_print_crash(ctx, &content, &path);
    Ok(0)
}

fn quote_path(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn cmd_pull(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &[], &[]).map_err(Error)?;
    let mut target = p.pos.first().cloned();
    let output = p.pos.get(1).cloned();
    let sess = ctx.connect(None).await?;
    let mut afc = open_crash_afc(&sess.rsd).await?;
    if target.is_none() {
        let ips = scan_all_crash_reports(&mut afc).await?;
        if ips.is_empty() {
            let _ = writeln!(ctx.out, "📭 未找到系统崩溃日志。");
            return Ok(1);
        }
        let first = ips[0].clone();
        let _ = writeln!(ctx.out, "🎯 自动选取最近一份崩溃日志: {first}");
        target = Some(first);
    }
    let target = target.unwrap();
    let fname = base_name(&target);
    let mut out_path = output.unwrap_or_else(|| format!("/var/minis/workspace/crash/{fname}"));
    let _ = writeln!(ctx.out, "⚡ 正在导出崩溃日志: {target} -> {out_path}...");
    let (real_path, content) = match read_report_content(&mut afc, &target).await {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(ctx.out, "❌ 导出崩溃日志失败: {e}");
            return Ok(1);
        }
    };
    if real_path != target {
        let _ = writeln!(ctx.out, "📎 实际路径: {real_path}");
    }
    if let Some(parent) = Path::new(&out_path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    if Path::new(&out_path).exists() {
        let pth = Path::new(&out_path);
        let base = pth
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let ext = pth
            .extension()
            .map(|s| format!(".{}", s.to_string_lossy()))
            .unwrap_or_default();
        let parent = pth.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let mut n = 1;
        loop {
            let cand = if parent.is_empty() {
                format!("{base}.{n}{ext}")
            } else {
                format!("{parent}/{base}.{n}{ext}")
            };
            if !Path::new(&cand).exists() {
                out_path = cand;
                break;
            }
            n += 1;
        }
        let _ = writeln!(ctx.out, "ℹ️  同名文件已存在，本次另存为: {out_path}");
    }
    std::fs::write(&out_path, &content)?;
    let _ = writeln!(ctx.out, "✅ 导出成功！文件大小: {} 字节", content.len());
    let _ = writeln!(ctx.out, "💾 文件位置: {out_path}");
    if let Some(rel) = out_path.strip_prefix("/var/minis/") {
        let encoded = quote_path(rel);
        let _ = writeln!(ctx.out, "📄 本地预览: [{fname}](minis://{encoded})");
    }
    Ok(0)
}

async fn cmd_latest(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-s", "--save", "--pull"], &[]).map_err(Error)?;
    let app_filter = p.pos.first().map(|s| s.to_lowercase());
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 查询最近一次系统崩溃/诊断日志...");
    let sess = ctx.connect(None).await?;
    let mut afc = open_crash_afc(&sess.rsd).await?;
    let mut ips = scan_all_crash_reports(&mut afc).await?;
    if let Some(kw) = &app_filter {
        ips.retain(|f| f.to_lowercase().contains(kw));
    }
    if ips.is_empty() {
        let _ = writeln!(ctx.out, "📭 未找到相关的最近崩溃日志。");
        return Ok(1);
    }
    let target = ips[0].clone();
    let _ = writeln!(ctx.out, "🎯 命中最新日志: {target}");
    let (real_path, content) = match read_report_content(&mut afc, &target).await {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(ctx.out, "❌ 读取日志失败: {e}");
            return Ok(1);
        }
    };
    parse_and_print_crash(ctx, &content, &real_path);
    if p.has(&["-s", "--save", "--pull"]) {
        let fname = base_name(&target);
        let out_dir = Path::new("/var/minis/workspace/crash");
        std::fs::create_dir_all(out_dir)?;
        let out_path = out_dir.join(&fname);
        std::fs::write(&out_path, &content)?;
        let _ = writeln!(ctx.out, "💾 已自动导出至本地: {}", out_path.display());
        let s = out_path.to_string_lossy().to_string();
        if let Some(rel) = s.strip_prefix("/var/minis/") {
            let encoded = quote_path(rel);
            let _ = writeln!(ctx.out, "📄 本地预览: [{fname}](minis://{encoded})");
        }
    }
    Ok(0)
}

fn bug_desc(id: &str) -> String {
    match id {
        "109" => "Crash (崩溃/内存越界)".into(),
        "145" => "Disk Writes Resource (系统磁盘高频写入超限)".into(),
        "188" => "Resource Exhaustion (CPU/磁盘超限)".into(),
        "228" => "App Hang (主线程 runloop 卡顿采样)".into(),
        "298" => "Jetsam Event (系统内存紧张杀后台)".into(),
        "288" => "Disk Writes Resource (高频写磁盘超限)".into(),
        "309" => "Watchdog Timeout (主线程卡死超限杀)".into(),
        _ => format!("未知类型 ({id})"),
    }
}

fn find_line_value(text: &str, prefix: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(prefix) {
            return Some(rest.trim().to_string());
        }
    }
    None
}

fn parse_and_print_crash(ctx: &mut Ctx, content: &[u8], target_name: &str) {
    let text = String::from_utf8_lossy(content).to_string();
    let lines: Vec<&str> = text.lines().collect();
    let mut header: Option<serde_json::Value> = None;
    let mut body = serde_json::Value::Null;
    let body_text = if lines.len() > 1 {
        lines[1..].join("\n")
    } else {
        String::new()
    };
    if let Some(first) = lines.first() {
        header = serde_json::from_str(first).ok();
    }
    if body_text.trim_start().starts_with('{') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body_text) {
            body = v;
        }
    }
    let header_ok = header.as_ref().map(|v| v.is_object()).unwrap_or(false);
    if !header_ok && !body.is_object() {
        let _ = writeln!(
            ctx.out,
            "⚠️  这份日志不是标准的 IPS/JSON 格式，无法结构化解析；下面直接给出原文前 40 行。"
        );
        for ln in lines.iter().take(40) {
            let _ = writeln!(ctx.out, "   {ln}");
        }
        return;
    }
    let header = header.unwrap_or(serde_json::Value::Null);
    let get_str = |v: &serde_json::Value, k: &str| -> Option<String> {
        match v.get(k) {
            Some(serde_json::Value::String(s)) => Some(s.clone()),
            Some(serde_json::Value::Number(n)) => Some(n.to_string()),
            _ => None,
        }
    };
    let bug_id = get_str(&header, "bug_type")
        .or_else(|| get_str(&body, "bug_type"))
        .unwrap_or_default();
    let bug_desc = if bug_id.is_empty() {
        "系统诊断报告".to_string()
    } else {
        bug_desc(&bug_id)
    };
    let mut proc_name = get_str(&body, "procName")
        .or_else(|| get_str(&body, "process"))
        .unwrap_or_else(|| base_name(target_name));
    if !body.is_object() {
        if let Some(v) = find_line_value(&text, "Process:")
            .or_else(|| find_line_value(&text, "Command:"))
        {
            proc_name = v.split_whitespace().next().unwrap_or(&proc_name).to_string();
        }
    } else if body.get("largestProcess").is_some() && body.get("procName").is_none() {
        if let Some(lp) = get_str(&body, "largestProcess") {
            proc_name = format!("{lp} (Jetsam 内存最大进程)");
        }
    }
    let timestamp = get_str(&header, "timestamp")
        .or_else(|| get_str(&body, "date"))
        .unwrap_or_else(|| "未知".into());

    let _ = writeln!(ctx.out, "\n{}", "═".repeat(76));
    let _ = writeln!(ctx.out, " 🔬 系统崩溃日志深度解析报告");
    let _ = writeln!(ctx.out, "{}", "═".repeat(76));
    let _ = writeln!(ctx.out, " • 故障类型:     \x1b[33m{bug_desc}\x1b[0m");
    let _ = writeln!(ctx.out, " • 发生时间:     {timestamp}");
    let _ = writeln!(ctx.out, " • 崩溃应用/进程: \x1b[36m{proc_name}\x1b[0m");
    if let Some(bid) = body
        .pointer("/bundleInfo/CFBundleIdentifier")
        .and_then(|v| v.as_str())
    {
        let _ = writeln!(ctx.out, " • Bundle ID:    {bid}");
    }
    if bug_id == "228" {
        if let Some(dur) = body.get("duration_ms").and_then(|v| v.as_f64()) {
            let _ = writeln!(
                ctx.out,
                " • 卡顿时长:     \x1b[33m{:.1}s\x1b[0m (runloop 超时阈值 7-10s)",
                dur / 1000.0
            );
        }
        if let Some(r) = find_line_value(&text, "Reason:") {
            let _ = writeln!(ctx.out, " • 报告原因:     {r}");
        }
        if let Some(r) = find_line_value(&text, "Time Since Fork:") {
            let _ = writeln!(ctx.out, " • 启动后时长:   {r} (卡在启动/任务早期)");
        }
        let _ = writeln!(ctx.out, " 💡 该类型是采样报告：进程通常没被杀，栈在报告正文的 Thread 段（按样本数看最深叶节点）");
    }
    if let Some(ex) = body.get("exception").filter(|v| v.is_object()) {
        let t = ex.get("type").map(|v| v.to_string()).unwrap_or_default();
        let sig = ex.get("signal").map(|v| v.to_string()).unwrap_or_default();
        let _ = writeln!(ctx.out, " • 异常代码:     \x1b[31m{t} ({sig})\x1b[0m");
        let sub = get_str(ex, "subtype").unwrap_or_else(|| "无".into());
        let _ = writeln!(ctx.out, " • 异常子代码:   {sub}");
    }
    if let Some(tr) = body.get("termination").filter(|v| v.is_object()) {
        let ns = get_str(tr, "namespace").unwrap_or_default();
        let ind = get_str(tr, "indicator").unwrap_or_default();
        let _ = writeln!(ctx.out, " • 终止原因:     \x1b[31m{ns} - 标志: {ind}\x1b[0m");
        if let Some(d) = get_str(tr, "details") {
            let _ = writeln!(ctx.out, " • 终止详情:     {d}");
        }
        if let Some(reasons) = tr.get("reasons").and_then(|v| v.as_array()) {
            if let Some(first) = reasons.first() {
                let joined: Vec<String> = first.to_string().split_whitespace().map(|s| s.to_string()).collect();
                let joined = joined.join(" ");
                let _ = writeln!(ctx.out, " • 终止详情:     {}", &joined[..joined.len().min(300)]);
            }
        }
    }
    let threads = body.get("threads").and_then(|v| v.as_array());
    let used_images = body.get("usedImages").and_then(|v| v.as_array());
    if let Some(threads) = threads {
        if let Some((idx, th)) = threads
            .iter()
            .enumerate()
            .find(|(_, t)| t.get("triggered").and_then(|v| v.as_bool()) == Some(true))
        {
            let _ = writeln!(ctx.out, "\n 💥 崩溃触发线程 [Thread {idx}]:");
            let _ = writeln!(ctx.out, " {}", " ─".repeat(38));
            if let Some(frames) = th.get("frames").and_then(|v| v.as_array()) {
                for f in frames.iter().take(15) {
                    let sym = get_str(f, "symbol").or_else(|| {
                        f.get("imageOffset")
                            .and_then(|v| v.as_i64())
                            .map(|off| format!("0x{off:x}"))
                    }).unwrap_or_else(|| "???".into());
                    let mut img = get_str(f, "imageName");
                    if img.is_none() {
                        if let Some(ii) = f.get("imageIndex").and_then(|v| v.as_u64()) {
                            if let Some(imgs) = used_images {
                                if let Some(im) = imgs.get(ii as usize) {
                                    img = get_str(im, "name").or_else(|| {
                                        get_str(im, "path").map(|p| base_name(&p))
                                    });
                                }
                            }
                        }
                    }
                    let img = img.unwrap_or_else(|| "binary".into());
                    let _ = writeln!(ctx.out, "   • {img:<24} {sym}");
                }
            }
        }
    } else if body.get("largestProcess").is_some() {
        let _ = writeln!(ctx.out, "\n ⚠️ 内存超限杀进程 (Jetsam):");
        if let Some(lp) = get_str(&body, "largestProcess") {
            let _ = writeln!(ctx.out, "   • 内存最大进程: {lp}");
        }
        if let Some(ps) = get_str(&body, "pageSize") {
            let _ = writeln!(ctx.out, "   • 页面水位:     {ps} 字节/页");
        }
    }
    let _ = writeln!(ctx.out, "{}\n", "═".repeat(76));
}