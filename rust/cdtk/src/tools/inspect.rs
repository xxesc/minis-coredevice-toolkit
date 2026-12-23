//! cdtk-inspect: 全局 WebKit / H5 远程调试与运行时穿透（WebInspector）。

use std::io::Write;
use std::time::Duration;

use super::{has_help, ArgParser, Ctx};
use crate::error::{Error, Result};
use crate::webinspector::{App, Page, WebInspector};

const HELP: &str = "用法: cdtk-inspect <命令> [参数]

命令:
  list [--json]                        枚举当前系统所有开放检查的 Web 容器与标签页
  eval <page_id> <script> -y           向指定 Web 页面注入执行 JavaScript 脚本
  dump <page_id> -y                    一键 Dump 页面的 Cookies / LocalStorage / SessionStorage
  nav <page_id> <url>                  远程控制目标页面跳转至 http/https URL

说明: eval/dump 必须显式追加 -y / --yes，脚本以页面自身权限运行，可读取该站全部凭据。
";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() || has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(if args.is_empty() { 2 } else { 0 });
    }
    match args[0].as_str() {
        "list" => cmd_list(ctx, &args[1..]).await,
        "eval" => cmd_eval(ctx, &args[1..]).await,
        "dump" => cmd_dump(ctx, &args[1..]).await,
        "nav" => cmd_nav(ctx, &args[1..]).await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

fn parse_page_id(raw: &str) -> Result<i64> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| Error(format!("page_id 必须是数字（用 cdtk-inspect list 查看）: {raw:?}")))
}

fn py_type_name(wir_type: &str) -> String {
    match wir_type {
        "WIRTypeAutomation" => "WirTypes.AUTOMATION".into(),
        "WIRTypeITML" => "WirTypes.ITML".into(),
        "WIRTypeJavaScript" => "WirTypes.JAVASCRIPT".into(),
        "WIRTypePage" => "WirTypes.PAGE".into(),
        "WIRTypeServiceWorker" => "WirTypes.SERVICE_WORKER".into(),
        "WIRTypeWeb" => "WirTypes.WEB".into(),
        "WIRTypeWebPage" => "WirTypes.WEB_PAGE".into(),
        other => other.to_string(),
    }
}

async fn get_target_app_and_page(
    wi: &mut WebInspector,
    page_id: Option<i64>,
) -> (Option<App>, Option<Page>) {
    for _ in 0..10 {
        let _ = wi.refresh_with_retries().await;
        if wi.has_apps() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    for app in wi.apps.clone() {
        let pages = wi.pages_for(&app.id);
        if let Some(pid) = page_id {
            if let Some(p) = pages.into_iter().find(|p| p.id == pid) {
                return (Some(app), Some(p));
            }
        } else if !pages.is_empty() {
            let pick = pages
                .iter()
                .find(|p| !p.url.starts_with("safari-web-extension://"))
                .cloned()
                .unwrap_or_else(|| pages[0].clone());
            return (Some(app), Some(pick));
        }
    }
    (None, None)
}

async fn cmd_list(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--json"], &[]).map_err(Error)?;
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 隧道探测系统 WebKit 远程检查器...");
    let t0 = std::time::Instant::now();
    let sess = ctx.connect(None).await?;
    let mut wi = WebInspector::connect(&sess.rsd).await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let _ = wi.refresh_with_retries().await;
    let mut groups: Vec<(String, Vec<Page>)> = Vec::new();
    for app in &wi.apps {
        let pages = wi.pages_for(&app.id);
        if !pages.is_empty() {
            groups.push((app.name.clone(), pages));
        }
    }
    if p.has(&["--json"]) {
        let mut out = serde_json::Map::new();
        for (app_name, pages) in &groups {
            let arr: Vec<serde_json::Value> = pages
                .iter()
                .map(|pg| {
                    serde_json::json!({
                        "page_id": pg.id,
                        "type": py_type_name(&pg.typ),
                        "title": pg.title,
                        "url": pg.url,
                    })
                })
                .collect();
            out.insert(app_name.clone(), serde_json::Value::Array(arr));
        }
        let _ = writeln!(
            ctx.out,
            "{}",
            serde_json::to_string_pretty(&serde_json::Value::Object(out)).unwrap_or_default()
        );
        return Ok(0);
    }
    let _ = writeln!(ctx.out, "\n{}", "═".repeat(74));
    let _ = writeln!(
        ctx.out,
        " 🌐 当前系统活跃的 WebKit / H5 容器 (共 {} 个应用)",
        groups.len()
    );
    let _ = writeln!(ctx.out, "{}", "═".repeat(74));
    if groups.is_empty() {
        let _ = writeln!(ctx.out, "  📭 当前未发现活跃且开放检查的 WebKit 页面。");
        let _ = writeln!(ctx.out, "  💡 提示: 请确保在【设置 ➡️ Safari 浏览器 ➡️ 高级】开启了「网页检查器」。");
        let _ = writeln!(ctx.out, "{}\n", "═".repeat(74));
        return Ok(0);
    }
    for (app_name, pages) in &groups {
        let _ = writeln!(
            ctx.out,
            " 📱 应用: \x1b[1;36m{app_name}\x1b[0m (发现 {} 个视窗/标签页)",
            pages.len()
        );
        for pg in pages {
            let title = if pg.title.is_empty() {
                "（无标题或后台页面）".to_string()
            } else {
                pg.title.clone()
            };
            let url = if pg.url.is_empty() {
                "about:blank".to_string()
            } else {
                pg.url.clone()
            };
            let (tag, is_ext) = if url.starts_with("safari-web-extension://") {
                ("\x1b[33m[插件扩展]\x1b[0m", true)
            } else {
                ("\x1b[32m[网页页面]\x1b[0m", false)
            };
            let _ = is_ext;
            let _ = writeln!(
                ctx.out,
                "   ├─ ID: \x1b[1;32m{:<3}\x1b[0m {} {}",
                pg.id, tag, title
            );
            let _ = writeln!(ctx.out, "   │  地址: {url}");
        }
        let _ = writeln!(ctx.out, "{}", "─".repeat(74));
    }
    let _ = writeln!(
        ctx.out,
        " 耗时: {:.2}s | 已枚举 {} 个应用",
        t0.elapsed().as_secs_f64(),
        groups.len()
    );
    let _ = writeln!(ctx.out, "{}\n", "═".repeat(74));
    Ok(0)
}

async fn open_for_page(
    ctx: &mut Ctx,
    page_id: i64,
) -> Result<Option<(WebInspector, crate::webinspector::InspectorSession, App, Page)>> {
    let sess = ctx.connect(None).await?;
    let mut wi = WebInspector::connect(&sess.rsd).await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (app, page) = get_target_app_and_page(&mut wi, Some(page_id)).await;
    let (Some(app), Some(page)) = (app, page) else {
        return Ok(None);
    };
    let insp = wi.open_inspector(&app.id, page.id, &page.typ).await?;
    Ok(Some((wi, insp, app, page)))
}

fn py_display(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "None".into(),
        serde_json::Value::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

async fn cmd_eval(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-y", "--yes"], &[]).map_err(Error)?;
    if p.pos.len() < 2 {
        return Err(Error("用法: cdtk-inspect eval <page_id> <script> -y".into()));
    }
    let page_id_raw = p.pos[0].clone();
    let script = p.pos[1].clone();
    if !p.has(&["-y", "--yes"]) {
        let _ = writeln!(ctx.out, "🛑 [安全阻断] 准备向 Web 页面 {page_id_raw} 注入 JavaScript");
        let _ = writeln!(ctx.out, "   警告：脚本以该页面自身权限执行，可读取/修改该站点的全部 Cookie 与存储。");
        let _ = writeln!(ctx.out, "   此高危操作必须显式追加 -y / --yes 参数方可执行。");
        return Ok(1);
    }
    let page_id = parse_page_id(&page_id_raw)?;
    let _ = writeln!(
        ctx.out,
        "⚡ 正在连接 WebKit 页面 ID: \x1b[1;32m{page_id}\x1b[0m 准备注入 JavaScript..."
    );
    let Some((mut wi, mut insp, app, page)) = open_for_page(ctx, page_id).await? else {
        let _ = writeln!(
            ctx.out,
            "❌ 未找到页面 ID 为 {page_id} 的活跃 Web 容器！请先运行 `cdtk-inspect list` 查看可用页面。"
        );
        return Ok(1);
    };
    let target_desc = if page.title.is_empty() {
        page.url.clone()
    } else {
        page.title.clone()
    };
    let _ = writeln!(ctx.out, "🎯 命中目标: [{}] -> {target_desc}", app.name);
    let _ = writeln!(ctx.out, "💉 注入表达式: \x1b[33m{script}\x1b[0m");
    let result = wi.evaluate(&mut insp, &script, true).await?;
    let _ = writeln!(ctx.out, "\n{}", "═".repeat(60));
    let _ = writeln!(ctx.out, " 🚀 JavaScript 执行结果:");
    let _ = writeln!(ctx.out, "{}", "═".repeat(60));
    if result.is_object() || result.is_array() {
        let _ = writeln!(
            ctx.out,
            "{}",
            serde_json::to_string_pretty(&result).unwrap_or_default()
        );
    } else {
        let _ = writeln!(ctx.out, "{}", py_display(&result));
    }
    let _ = writeln!(ctx.out, "{}\n", "═".repeat(60));
    wi.close_session(&insp).await;
    Ok(0)
}

const DUMP_JS: &str = r#"
    (() => {
        const result = {
            title: document.title,
            url: location.href,
            cookie: document.cookie,
            localStorage: {},
            sessionStorage: {}
        };
        try {
            for (let i = 0; i < localStorage.length; i++) {
                const k = localStorage.key(i);
                result.localStorage[k] = localStorage.getItem(k);
            }
        } catch(e) { result.localStorage_error = String(e); }
        try {
            for (let i = 0; i < sessionStorage.length; i++) {
                const k = sessionStorage.key(i);
                result.sessionStorage[k] = sessionStorage.getItem(k);
            }
        } catch(e) { result.sessionStorage_error = String(e); }
        return result;
    })()
    "#;

async fn cmd_dump(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-y", "--yes"], &[]).map_err(Error)?;
    let Some(page_raw) = p.pos.first().cloned() else {
        return Err(Error("用法: cdtk-inspect dump <page_id> -y".into()));
    };
    if !p.has(&["-y", "--yes"]) {
        let _ = writeln!(
            ctx.out,
            "🛑 [安全阻断] dump 会把目标页面的全部 Cookie / LocalStorage / SessionStorage 明文打印到终端（可能被日志留存）。确认请加 -y。"
        );
        return Ok(1);
    }
    let page_id = parse_page_id(&page_raw)?;
    let _ = writeln!(
        ctx.out,
        "⚡ 正在深度提取页面 ID: \x1b[1;32m{page_id}\x1b[0m 的存储凭据 (Cookies / LocalStorage)..."
    );
    let Some((mut wi, mut insp, _app, _page)) = open_for_page(ctx, page_id).await? else {
        let _ = writeln!(ctx.out, "❌ 未找到页面 ID 为 {page_id} 的活跃 Web 容器！");
        return Ok(1);
    };
    let data = wi.evaluate(&mut insp, DUMP_JS, true).await?;
    wi.close_session(&insp).await;
    let Some(obj) = data.as_object() else {
        let _ = writeln!(
            ctx.out,
            "❌ 页面没有返回结构化结果（可能不是普通网页）: {data}"
        );
        return Ok(1);
    };
    let title = obj.get("title").map(py_display).unwrap_or_else(|| "None".into());
    let url = obj.get("url").map(py_display).unwrap_or_else(|| "None".into());
    let cookie = obj
        .get("cookie")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("（无 Cookie）");
    let _ = writeln!(ctx.out, "\n{}", "═".repeat(70));
    let _ = writeln!(ctx.out, " 🔑 页面凭据与存储提取报告 (ID: {page_id})");
    let _ = writeln!(ctx.out, "{}", "═".repeat(70));
    let _ = writeln!(ctx.out, "  • 网页标题: {title}");
    let _ = writeln!(ctx.out, "  • 网页地址: {url}");
    let _ = writeln!(ctx.out, "  • Cookies : {cookie}");
    let ls_map = obj.get("localStorage").and_then(|v| v.as_object());
    let ls_count = ls_map.map(|m| m.len()).unwrap_or(0);
    let _ = writeln!(ctx.out, "  • LocalStorage ({ls_count} 项):");
    if let Some(m) = ls_map {
        for (k, v) in m {
            let s = py_display(v);
            let s: String = s.chars().take(100).collect();
            let _ = writeln!(ctx.out, "     - {k}: {s}");
        }
    }
    let ss_map = obj.get("sessionStorage").and_then(|v| v.as_object());
    let ss_count = ss_map.map(|m| m.len()).unwrap_or(0);
    let _ = writeln!(ctx.out, "  • SessionStorage ({ss_count} 项):");
    if let Some(m) = ss_map {
        for (k, v) in m {
            let s = py_display(v);
            let s: String = s.chars().take(100).collect();
            let _ = writeln!(ctx.out, "     - {k}: {s}");
        }
    }
    let _ = writeln!(ctx.out, "{}\n", "═".repeat(70));
    Ok(0)
}

async fn cmd_nav(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &[], &[]).map_err(Error)?;
    if p.pos.len() < 2 {
        return Err(Error("用法: cdtk-inspect nav <page_id> <url>".into()));
    }
    let page_raw = p.pos[0].clone();
    let url = p.pos[1].clone();
    let page_id = parse_page_id(&page_raw)?;
    let _ = writeln!(
        ctx.out,
        "⚡ 正在远程控制页面 ID: \x1b[1;32m{page_id}\x1b[0m 跳转到: {url}..."
    );
    let lower = url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        let _ = writeln!(ctx.err, "❌ 只接受 http/https URL");
        return Ok(2);
    }
    let Some((mut wi, mut insp, _app, _page)) = open_for_page(ctx, page_id).await? else {
        let _ = writeln!(ctx.out, "❌ 未找到页面 ID 为 {page_id} 的活跃 Web 容器！");
        return Ok(1);
    };
    let expr = format!("window.location = {}", serde_json::to_string(&url).unwrap_or_else(|_| "\"\"".into()));
    let _ = wi.evaluate(&mut insp, &expr, true).await?;
    wi.close_session(&insp).await;
    let _ = writeln!(ctx.out, "🎉 指令已发送，页面正在导航至: {url}");
    Ok(0)
}