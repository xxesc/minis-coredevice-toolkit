//! cdtk-profile: iOS 描述文件 (Configuration Profile) 底层管理（MCInstall）。

use std::io::Write;
use std::path::Path;

use super::{has_help, plist_str_list, ArgParser, Ctx};
use crate::error::{Error, Result};
use crate::lockdown_services as ls;
use crate::util::{pbool, pint, pstr, plist_from_bytes, plist_to_json};

const HELP: &str = "用法: cdtk-profile <命令> [参数]

命令:
  list [-v/--verbose] [--json]        枚举设备上已安装的全部 Configuration Profiles
  install <path> [--keybag PEM] [-y/--yes]
                                      向设备安装 .mobileconfig 描述文件
  remove <PayloadIdentifier> [-y/--yes]
                                      从设备移除指定的描述文件

说明: 高危操作（install/remove）必须显式追加 -y / --yes。
";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() || has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(if args.is_empty() { 2 } else { 0 });
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];
    match cmd {
        "list" => cmd_list(ctx, rest).await,
        "install" => cmd_install(ctx, rest).await,
        "remove" => cmd_remove(ctx, rest).await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

async fn cmd_list(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-v", "--verbose", "--json"], &[]).map_err(Error)?;
    let verbose = p.has(&["-v", "--verbose"]);
    let json_mode = p.has(&["--json"]);
    let _ = writeln!(
        ctx.out,
        "⚡ 正在通过 CoreDevice RSD 隧道连接 com.apple.mobile.MCInstall.shim.remote ..."
    );
    let sess = ctx.connect(None).await?;
    let mut mc = ls::mc_connect(&sess.rsd).await?;
    let metadata = ls::mc_get_profile_list(&mut mc).await?;
    if json_mode {
        let _ = writeln!(
            ctx.out,
            "{}",
            serde_json::to_string_pretty(&plist_to_json(&plist::Value::Dictionary(metadata)))
                .unwrap_or_default()
        );
        return Ok(0);
    }
    if metadata.is_empty() {
        let _ = writeln!(ctx.out, "\n📭 设备上没有已安装的 Configuration Profile（0 个）");
        return Ok(0);
    }
    let _ = writeln!(
        ctx.out,
        "\n📋 已安装描述文件（共 {} 个）",
        metadata.len()
    );
    let _ = writeln!(ctx.out, "{}", "=".repeat(78));
    let mut idx = 0;
    for (ident, meta_v) in metadata.iter() {
        idx += 1;
        let Some(meta) = meta_v.as_dictionary() else { continue };
        let name = pstr(meta, "PayloadDisplayName").unwrap_or_default();
        let pid = pstr(meta, "PayloadIdentifier").unwrap_or_else(|| ident.to_string());
        let uuid = pstr(meta, "PayloadUUID").unwrap_or_default();
        let _ = writeln!(ctx.out, " {idx}. {}", if name.is_empty() { "(未命名)" } else { &name });
        let _ = writeln!(ctx.out, "    PayloadIdentifier : {pid}");
        let _ = writeln!(ctx.out, "    PayloadUUID       : {uuid}");
        if verbose {
            let ver = pint(meta, "PayloadVersion")
                .map(|v| v.to_string())
                .or_else(|| pstr(meta, "PayloadVersion"))
                .unwrap_or_default();
            let ty = pstr(meta, "PayloadType").unwrap_or_default();
            let _ = writeln!(ctx.out, "    PayloadVersion    : {ver}");
            if !ty.is_empty() {
                let _ = writeln!(ctx.out, "    PayloadType       : {ty}");
            }
        }
    }
    let _ = writeln!(ctx.out, "{}", "=".repeat(78));
    Ok(0)
}

fn describe_payload(path: &str) -> Result<(Vec<u8>, String)> {
    let p = Path::new(path);
    if !p.is_file() {
        return Err(Error(format!("错误：找不到描述文件 {path}")));
    }
    let data = std::fs::read(p)?;
    if data.is_empty() {
        return Err(Error(format!("错误：描述文件为空 {path}")));
    }
    let mut name = p
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string());
    if let Ok(pl) = plist_from_bytes(&data) {
        if let Some(d) = pl.as_dictionary() {
            if let Some(n) = pstr(d, "PayloadDisplayName").or_else(|| pstr(d, "PayloadIdentifier")) {
                name = n;
            }
        }
    }
    Ok((data, name))
}

fn resolve_keybag(explicit: Option<String>) -> Result<Option<String>> {
    let path = match explicit {
        Some(p) => Some(p),
        None => std::env::var("CDTK_PROFILE_KEYBAG").ok().filter(|s| !s.is_empty()),
    };
    let Some(path) = path else { return Ok(None) };
    if !Path::new(&path).is_file() {
        return Err(Error(format!("指定的监管身份文件不存在: {path}")));
    }
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let head: String = raw.chars().take(4096).collect();
    if !head.contains("-----BEGIN") || !head.contains("PRIVATE KEY") {
        return Err(Error(format!("监管身份文件看起来不是 PEM 私钥: {path}")));
    }
    Ok(Some(path))
}

async fn cmd_install(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-y", "--yes"], &["--keybag"]).map_err(Error)?;
    let Some(path) = p.pos.first().cloned() else {
        return Err(Error("用法: cdtk-profile install <path> [--keybag PEM] [-y/--yes]".into()));
    };
    if !p.has(&["-y", "--yes"]) {
        let _ = writeln!(ctx.out, "🛑 [安全阻断] 准备安装描述文件: {path}");
        let _ = writeln!(ctx.out, "   警告：安装描述文件可能会改变系统网络、CA 根证书信任或设备管理策略！");
        let _ = writeln!(ctx.out, "   为确保安全，此高危操作必须显式追加 -y / --yes 参数方可执行。");
        return Ok(1);
    }
    let (payload, display_name) = describe_payload(&path)?;
    let keybag = resolve_keybag(p.get(&["--keybag"]))?;
    let base = Path::new(&path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let _ = writeln!(
        ctx.out,
        "⚡ 目标描述文件: {display_name} ({base}, {} bytes)",
        payload.len()
    );
    let _ = writeln!(
        ctx.out,
        "⚡ 正在通过 CoreDevice RSD 隧道连接 com.apple.mobile.MCInstall.shim.remote ..."
    );
    let sess = ctx.connect(None).await?;
    let mut mc = ls::mc_connect(&sess.rsd).await?;
    let mode;
    if let Some(kb) = keybag {
        let _ = writeln!(ctx.out, "🔑 检测到监管身份 keybag: {kb}");
        let pem = std::fs::read(&kb)?;
        ls::mc_install_profile_supervised(&mut mc, &pem, &payload).await?;
        mode = "InstallProfileSilent（监管静默，设备零弹窗）".to_string();
    } else {
        match ls::mc_install_profile_silent(&mut mc, &payload).await {
            Ok(()) => {
                mode = "InstallProfileSilent（协议层静默）".to_string();
            }
            Err(e) => {
                let _ = writeln!(
                    ctx.out,
                    "ℹ️  静默下发未获确认（{}），改用常规下发…",
                    truncate_chars(&e.to_string(), 120)
                );
                match ls::mc_install_profile(&mut mc, &payload).await {
                    Ok(()) => {
                        mode = "InstallProfile（经 MCInstall 直接下发，免跳转 Safari）".to_string();
                    }
                    Err(e2) => {
                        let _ = writeln!(ctx.err, "❌ 描述文件下发失败: {e2}");
                        return Ok(1);
                    }
                }
            }
        }
    }
    let metadata = ls::mc_get_profile_list(&mut mc).await?;
    let ident = plist_from_bytes(&payload)
        .ok()
        .and_then(|pl| pl.as_dictionary().and_then(|d| pstr(d, "PayloadIdentifier")));
    if ident.is_none() {
        let _ = writeln!(
            ctx.out,
            "ℹ️  无法从文件本身读出 PayloadIdentifier（多为 CMS 签名包裹），改用设备返回的列表做匹配。"
        );
    }
    let installed = ident
        .as_ref()
        .and_then(|id| metadata.get(id))
        .and_then(|v| v.as_dictionary())
        .cloned();

    let _ = writeln!(ctx.out, "\n{}", "=".repeat(60));
    if installed.is_some() {
        let _ = writeln!(ctx.out, "🎉 描述文件已安装，且在系统列表中可见");
    } else {
        let _ = writeln!(ctx.out, "📨 描述文件已下发，但系统列表里还查不到它");
    }
    let _ = writeln!(ctx.out, "  • 名称:     {display_name}");
    let _ = writeln!(ctx.out, "  • 安装模式: {mode}");
    if let Some(m) = &installed {
        let _ = writeln!(
            ctx.out,
            "  • Identifier: {}",
            pstr(m, "PayloadIdentifier").unwrap_or_default()
        );
        let _ = writeln!(ctx.out, "  • UUID:       {}", pstr(m, "PayloadUUID").unwrap_or_default());
    } else {
        let _ = writeln!(ctx.out, "  • 状态提示: 多半还在系统安装队列里。个人非监管设备需在「设置 ➔ 已下载描述文件」输一次密码完成激活；完成后用 cdtk-profile list 复核。");
    }
    let _ = writeln!(ctx.out, "{}", "=".repeat(60));
    Ok(if installed.is_some() { 0 } else { 2 })
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

async fn cmd_remove(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-y", "--yes"], &[]).map_err(Error)?;
    let Some(ident_raw) = p.pos.first().cloned() else {
        return Err(Error("错误：必须指定要移除的 PayloadIdentifier".into()));
    };
    let ident = ident_raw.trim().to_string();
    if ident.is_empty() {
        return Err(Error("错误：必须指定要移除的 PayloadIdentifier".into()));
    }
    if !p.has(&["-y", "--yes"]) {
        let _ = writeln!(ctx.out, "🛑 [安全阻断] 准备从系统彻底移除描述文件: {ident}");
        let _ = writeln!(ctx.out, "   警告：移除描述文件将永久注销相关安全策略或证书凭据！");
        let _ = writeln!(ctx.out, "   为确保安全，此高危操作必须显式追加 -y / --yes 参数方可执行。");
        return Ok(1);
    }
    let _ = writeln!(ctx.out, "⚡ 目标移除 Identifier: {ident}");
    let _ = writeln!(
        ctx.out,
        "⚡ 正在通过 CoreDevice RSD 隧道连接 com.apple.mobile.MCInstall.shim.remote ..."
    );
    let sess = ctx.connect(None).await?;
    let mut mc = ls::mc_connect(&sess.rsd).await?;
    let metadata = ls::mc_get_profile_list(&mut mc).await?;
    let target = metadata.get(&ident).and_then(|v| v.as_dictionary());
    let Some(target) = target else {
        let matches: Vec<String> = metadata
            .keys()
            .filter(|k| k.to_lowercase().contains(&ident.to_lowercase()))
            .map(|k| k.to_string())
            .collect();
        if !matches.is_empty() {
            let _ = writeln!(
                ctx.out,
                "❌ Identifier 必须精确匹配。'{ident}' 只是以下条目的子串："
            );
            for m in matches {
                let _ = writeln!(ctx.out, "   • {m}");
            }
            let _ = writeln!(ctx.out, "   请从上面复制完整 Identifier 重试。");
        } else {
            let _ = writeln!(
                ctx.out,
                "❌ 未找到 Identifier 为 '{ident}' 的描述文件。请运行 cdtk-profile list 核对。"
            );
        }
        return Ok(1);
    };
    let display = pstr(target, "PayloadDisplayName").filter(|s| !s.is_empty()).unwrap_or_else(|| ident.clone());
    let _ = writeln!(ctx.out, "🚀 正在移除: {display} ...");
    ls::mc_remove_profile(&mut mc, &ident).await?;
    let metadata2 = ls::mc_get_profile_list(&mut mc).await?;
    if !metadata2.contains_key(&ident) {
        let _ = writeln!(ctx.out, "✅ 成功移除描述文件: {display} ({ident})");
        Ok(0)
    } else {
        let _ = writeln!(
            ctx.out,
            "⚠️ 移除指令已发送，但该描述文件仍显示在列表中，可能受到系统 MDM 限制。"
        );
        Ok(2)
    }
}

// 保留未使用导入消除告警
#[allow(dead_code)]
fn _unused(_: Vec<String>, _: fn(&plist::Dictionary, &str) -> Option<bool>) {
    let _ = plist_str_list(None);
    let _ = pbool;
}