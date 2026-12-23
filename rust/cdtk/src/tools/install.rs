//! cdtk-install: iOS 侧载与应用安装中枢（installation_proxy + AFC 流式上传 + 本地重签）。

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use super::{has_help, ArgParser, Ctx};
use crate::afc::open_media_afc;
use crate::error::{Error, Result};
use crate::installation_proxy::InstallProxy;
use crate::util::{pstr, plist_from_bytes, plist_to_binary, plist_to_json, plist_to_xml};

const HELP: &str = "用法: cdtk-install <命令> [参数]

命令:
  list [-f/--filter 关键字] [-a/--all]
                         枚举设备已安装的应用 (默认仅用户安装)
  info <bundle_id或名称> [--json]
                         深度透视指定 App 的沙盒路径、签名证书与权限元数据
  install <ipa> -y [--sign|--no-sign] [-b/--bundle-id ID] [-n/--name 名字]
          [--cert P12] [--prov MOBILEPROVISION] [-p/--password 密码]
                         向设备推送安装 IPA 文件（超过 256MB 自动 AFC 流式上传）
  uninstall <bundle_id> -y
                         从设备卸载指定应用

说明: install/uninstall 必须显式追加 -y / --yes。本地重签优先 zsign，回退 rcodesign。
";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() || has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(if args.is_empty() { 2 } else { 0 });
    }
    match args[0].as_str() {
        "list" => cmd_list(ctx, &args[1..]).await,
        "info" => cmd_info(ctx, &args[1..]).await,
        "install" => cmd_install(ctx, &args[1..]).await,
        "uninstall" => cmd_uninstall(ctx, &args[1..]).await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

async fn get_apps_filtered(
    ip: &mut InstallProxy,
    application_type: &str,
    bundle_ids: Option<Vec<String>>,
) -> Result<plist::Dictionary> {
    let mut opts = plist::Dictionary::new();
    opts.insert("ApplicationType".into(), plist::Value::String(application_type.into()));
    opts.insert("CalculateSizes".into(), plist::Value::Boolean(false));
    if let Some(ids) = bundle_ids {
        opts.insert(
            "BundleIdentifiers".into(),
            plist::Value::Array(ids.into_iter().map(plist::Value::String).collect()),
        );
    }
    ip.lookup(opts).await
}

async fn cmd_list(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-a", "--all"], &["-f", "--filter"]).map_err(Error)?;
    let filter = p.get(&["-f", "--filter"]).map(|s| s.to_lowercase());
    let app_type = if p.has(&["-a", "--all"]) { "Any" } else { "User" };
    let sess = ctx.connect(None).await?;
    let _ = writeln!(
        ctx.out,
        "📱 设备就绪: iOS {} ({})",
        sess.rsd.product_version(),
        sess.rsd.product_build_version()
    );
    let mut ip = InstallProxy::connect(&sess.rsd).await?;
    let apps = get_apps_filtered(&mut ip, app_type, None).await?;
    let mut rows: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (bid, meta_v) in apps.iter() {
        let Some(meta) = meta_v.as_dictionary() else { continue };
        let name = pstr(meta, "CFBundleDisplayName")
            .filter(|s| !s.is_empty())
            .or_else(|| pstr(meta, "CFBundleName"))
            .unwrap_or_default();
        let ver = pstr(meta, "CFBundleShortVersionString").unwrap_or_default();
        if let Some(f) = &filter {
            if !bid.to_lowercase().contains(f) && !name.to_lowercase().contains(f) {
                continue;
            }
        }
        rows.insert(bid.to_string(), (name, ver));
    }
    let _ = writeln!(ctx.out, "📦 共查询到 {} 个已安装应用:", rows.len());
    let _ = writeln!(ctx.out, "{:<25} {:<14} Bundle Identifier", "应用名称", "版本");
    let _ = writeln!(ctx.out, "{}", "-".repeat(65));
    let mut list: Vec<(&String, &(String, String))> = rows.iter().collect();
    list.sort_by(|a, b| a.1 .0.cmp(&b.1 .0));
    for (bid, (name, ver)) in list {
        let _ = writeln!(ctx.out, "{name:<25} {ver:<14} {bid}");
    }
    Ok(0)
}

async fn cmd_info(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--json"], &[]).map_err(Error)?;
    let Some(target) = p.pos.first().cloned() else {
        return Err(Error("用法: cdtk-install info <bundle_id或名称> [--json]".into()));
    };
    let target = target.trim().to_string();
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 查询应用元数据: {target}...");
    let sess = ctx.connect(None).await?;
    let mut ip = InstallProxy::connect(&sess.rsd).await?;
    let apps = get_apps_filtered(&mut ip, "Any", Some(vec![target.clone()])).await?;
    let (bid, app_meta) = if apps.is_empty() {
        let all = get_apps_filtered(&mut ip, "Any", None).await?;
        let mut candidates: Vec<(String, plist::Dictionary)> = Vec::new();
        let low = target.to_lowercase();
        for (k, v) in all.iter() {
            let Some(m) = v.as_dictionary() else { continue };
            let name = pstr(m, "CFBundleDisplayName")
                .filter(|s| !s.is_empty())
                .or_else(|| pstr(m, "CFBundleName"))
                .unwrap_or_default();
            if k.to_lowercase().contains(&low) || name.to_lowercase().contains(&low) {
                candidates.push((k.to_string(), m.clone()));
            }
        }
        if candidates.is_empty() {
            let _ = writeln!(ctx.out, "❌ 未找到匹配的应用: {target}");
            return Ok(1);
        }
        if candidates.len() > 1 {
            let _ = writeln!(ctx.out, "🔍 找到 {} 个候选应用，请输入完整的 Bundle ID 进行详查:", candidates.len());
            for (cbid, cm) in &candidates {
                let cname = pstr(cm, "CFBundleDisplayName")
                    .filter(|s| !s.is_empty())
                    .or_else(|| pstr(cm, "CFBundleName"))
                    .unwrap_or_default();
                let _ = writeln!(ctx.out, "  • {cname:<20} {cbid}");
            }
            return Ok(0);
        }
        candidates.remove(0)
    } else {
        let (k, v) = apps.iter().next().unwrap();
        (k.to_string(), v.as_dictionary().cloned().unwrap_or_default())
    };
    if p.has(&["--json"]) {
        let mut root = plist::Dictionary::new();
        root.insert(bid.clone(), plist::Value::Dictionary(app_meta.clone()));
        let j = plist_to_json(&plist::Value::Dictionary(root));
        let _ = writeln!(ctx.out, "{}", serde_json::to_string_pretty(&j).unwrap_or_default());
        return Ok(0);
    }
    let sget = |k: &str| pstr(&app_meta, k).filter(|s| !s.is_empty());
    let name = sget("CFBundleDisplayName")
        .or_else(|| sget("CFBundleName"))
        .unwrap_or_else(|| "未知".into());
    let ver = sget("CFBundleShortVersionString").unwrap_or_else(|| "未知".into());
    let build = sget("CFBundleVersion").unwrap_or_else(|| "未知".into());
    let app_type = sget("ApplicationType").unwrap_or_else(|| "未知".into());
    let signer = sget("SignerIdentity").unwrap_or_else(|| "App Store 官方或系统预装".into());
    let validated = app_meta
        .get("ProfileValidated")
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);
    let bundle_path = sget("Path").unwrap_or_else(|| "未知".into());
    let data_container = sget("Container").unwrap_or_else(|| "无独立数据沙盒 (或系统只读)".into());
    let ent = app_meta.get("Entitlements").and_then(|v| v.as_dictionary());
    let groups: Vec<String> = ent
        .and_then(|e| e.get("com.apple.security.application-groups"))
        .map(|v| super::plist_str_list(Some(v)))
        .unwrap_or_default();
    let bg_modes = app_meta
        .get("UIBackgroundModes")
        .map(|v| super::plist_str_list(Some(v)))
        .unwrap_or_default();
    let url_schemes: Vec<String> = app_meta
        .get("CFBundleURLTypes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|u| u.as_dictionary())
                .flat_map(|u| {
                    u.get("CFBundleURLSchemes")
                        .map(|s| super::plist_str_list(Some(s)))
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let doc_names: Vec<String> = app_meta
        .get("CFBundleDocumentTypes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|d| d.as_dictionary())
                .map(|d| pstr(d, "CFBundleTypeName").unwrap_or_else(|| "Document".into()))
                .collect()
        })
        .unwrap_or_default();

    let _ = writeln!(ctx.out, "\n{}", "=".repeat(65));
    let _ = writeln!(ctx.out, "           📱 应用深度透视报告: {name}");
    let _ = writeln!(ctx.out, "{}", "=".repeat(65));
    let _ = writeln!(ctx.out, "  • 应用名称:         {name}");
    let _ = writeln!(ctx.out, "  • Bundle ID:        {bid}");
    let _ = writeln!(ctx.out, "  • 版本 / Build:     v{ver} (Build {build})");
    let _ = writeln!(ctx.out, "  • 应用类型:         {app_type}");
    let _ = writeln!(ctx.out, "  • 代码签名主体:     {signer}");
    let _ = writeln!(
        ctx.out,
        "  • 描述文件验证:     {}",
        if validated {
            "✅ 已通过 (ProfileValidated)"
        } else {
            "ℹ️ 未使用个人描述文件 / 原生受信任"
        }
    );
    let _ = writeln!(ctx.out, "  • 程序包物理路径:   {bundle_path}");
    let _ = writeln!(ctx.out, "  • 真实数据沙盒目录: {data_container}");
    if !groups.is_empty() {
        let _ = writeln!(ctx.out, "  • App Groups 共享组:");
        for g in groups {
            let _ = writeln!(ctx.out, "      - {g}");
        }
    }
    if !bg_modes.is_empty() {
        let _ = writeln!(ctx.out, "  • 后台权限 (Background Modes): {}", bg_modes.join(", "));
    }
    if !url_schemes.is_empty() {
        let _ = writeln!(ctx.out, "  • 注册 URL Schemes:           {}", url_schemes.join(", "));
    }
    if !doc_names.is_empty() {
        let tail = if doc_names.len() > 5 { " 等" } else { "" };
        let _ = writeln!(
            ctx.out,
            "  • 支持打开文档类型:           {}{}",
            doc_names.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
            tail
        );
    }
    let _ = writeln!(ctx.out, "{}\n", "=".repeat(65));
    Ok(0)
}

// ── 本地签名 ────────────────────────────────────────────────────────────────

fn find_in_path(name: &str) -> Option<String> {
    let p = Path::new(name);
    if p.is_file() {
        return Some(name.to_string());
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand.to_string_lossy().to_string());
        }
    }
    None
}

fn find_zsign() -> Option<String> {
    if Path::new("/usr/local/bin/zsign").is_file() {
        return Some("/usr/local/bin/zsign".into());
    }
    find_in_path("zsign")
}

fn find_rcodesign() -> Option<String> {
    if Path::new("/usr/local/bin/rcodesign").is_file() {
        return Some("/usr/local/bin/rcodesign".into());
    }
    find_in_path("rcodesign")
}

struct IpaInfo {
    bid: String,
    has_signature: bool,
}

fn inspect_ipa(path: &str) -> Result<IpaInfo> {
    let file = std::fs::File::open(path).map_err(|e| Error(format!("无法作为 zip 打开 IPA（文件损坏或不是 IPA）: {e}")))?;
    let mut z = zip::ZipArchive::new(file).map_err(|e| Error(format!("无法作为 zip 打开 IPA（文件损坏或不是 IPA）: {e}")))?;
    let mut names: Vec<String> = Vec::new();
    for i in 0..z.len() {
        if let Ok(f) = z.by_index_raw(i) {
            names.push(f.name().to_string());
        }
    }
    let mut main_app = String::new();
    for n in &names {
        let parts: Vec<&str> = n.split('/').collect();
        if parts.len() >= 2 && parts[0] == "Payload" && parts[1].ends_with(".app") {
            main_app = parts[1].to_string();
            break;
        }
    }
    let mut bid = String::new();
    for n in &names {
        if n.ends_with("Info.plist") && n.matches('/').count() == 2 {
            if let Ok(mut f) = z.by_index(names.iter().position(|x| x == n).unwrap_or(0)) {
                let mut buf = Vec::new();
                if f.read_to_end(&mut buf).is_ok() {
                    if let Ok(pl) = plist_from_bytes(&buf) {
                        if let Some(d) = pl.as_dictionary() {
                            bid = pstr(d, "CFBundleIdentifier").unwrap_or_default();
                        }
                    }
                }
            }
        }
    }
    let has_signature = !main_app.is_empty()
        && names.iter().any(|n| n == &format!("Payload/{main_app}/_CodeSignature/CodeResources"));
    Ok(IpaInfo { bid, has_signature })
}

struct Assets {
    p12: String,
    prov: String,
    pwd: String,
}

fn find_signing_assets(
    ctx: &mut Ctx,
    cert_arg: Option<String>,
    prov_arg: Option<String>,
    pass_arg: Option<String>,
) -> Result<Option<Assets>> {
    let mut p12 = cert_arg.or_else(|| std::env::var("CDTK_SIGN_CERT").ok().filter(|s| !s.is_empty()));
    let mut prov = prov_arg.or_else(|| std::env::var("CDTK_SIGN_PROV").ok().filter(|s| !s.is_empty()));
    let pwd = pass_arg.or_else(|| std::env::var("CDTK_SIGN_PASS").ok().filter(|s| !s.is_empty()));
    if p12.is_none() || prov.is_none() {
        let dir = Path::new("/var/minis/workspace/cdtk");
        if dir.is_dir() {
            let mut p12s: Vec<PathBuf> = Vec::new();
            let mut provs: Vec<PathBuf> = Vec::new();
            let mut pwds: Vec<PathBuf> = Vec::new();
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    let fname = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    if fname.ends_with(".p12") {
                        p12s.push(p);
                    } else if fname.ends_with(".mobileprovision") {
                        provs.push(p);
                    } else if fname.ends_with(".txt") && (fname.contains("pwd") || fname.contains("pass")) {
                        pwds.push(p);
                    }
                }
            }
            p12s.sort();
            provs.sort();
            pwds.sort();
            if p12.is_none() {
                if let Some(p) = p12s.first() {
                    p12 = Some(p.to_string_lossy().to_string());
                }
            }
            if prov.is_none() {
                if let Some(p) = provs.first() {
                    prov = Some(p.to_string_lossy().to_string());
                }
            }
            if pwd.is_none() {
                if let Some(p) = pwds.first() {
                    let ps = p.to_string_lossy().to_string();
                    let _ = writeln!(ctx.err, "ℹ️  发现疑似密码文件 {ps}（CDTK 不会自动读取）");
                    let _ = writeln!(
                        ctx.err,
                        "   需要时请显式传入: --password \"$(cat {ps})\" 或 export CDTK_SIGN_PASS=..."
                    );
                }
            }
        }
    }
    if let Some(p) = &p12 {
        if !Path::new(p).is_file() {
            return Err(Error(format!("指定的 P12 证书文件不存在: {p}")));
        }
    }
    if let Some(p) = &prov {
        if !Path::new(p).is_file() {
            return Err(Error(format!("指定的描述文件不存在: {p}")));
        }
    }
    match (p12, prov) {
        (Some(p12), Some(prov)) => {
            let Some(pwd) = pwd else {
                return Err(Error(
                    "检测到签名证书，但未提供证书密码！\n为防止密钥错误，CDTK 拒绝使用不可靠的默认密码。\n请通过 --password 参数或环境变量 export CDTK_SIGN_PASS=xxx 提供密码。".into(),
                ));
            };
            let p12n = Path::new(&p12).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let provn = Path::new(&prov).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let _ = writeln!(ctx.out, "🔑 使用签名资产: 证书={p12n}, 描述文件={provn}");
            Ok(Some(Assets { p12, prov, pwd }))
        }
        _ => Ok(None),
    }
}

fn load_profile_plist(prov_path: &str) -> Result<plist::Value> {
    let data = std::fs::read(prov_path)?;
    let start = data
        .windows(5)
        .position(|w| w == b"<?xml")
        .ok_or_else(|| Error("无法解析描述文件：没找到 XML plist 载荷".into()))?;
    let tail = b"</plist>";
    let end = data
        .windows(tail.len())
        .rposition(|w| w == tail)
        .ok_or_else(|| Error("无法解析描述文件：没找到 XML plist 载荷".into()))?;
    if end + tail.len() <= start {
        return Err(Error("无法解析描述文件：XML plist 载荷不完整".into()));
    }
    plist_from_bytes(&data[start..end + tail.len()])
}

fn team_prefix(ents: &plist::Dictionary) -> String {
    pstr(ents, "application-identifier")
        .and_then(|s| s.split_once('.').map(|(t, _)| t.to_string()))
        .unwrap_or_default()
}

fn ext_entitlements(
    ents: &plist::Dictionary,
    old_main_bid: &str,
    new_main_bid: &str,
    ext_bid: &str,
) -> plist::Dictionary {
    let mut e = ents.clone();
    let team = team_prefix(ents);
    if let Some(aid) = pstr(ents, "application-identifier") {
        if aid.ends_with(".*") && !team.is_empty() && !ext_bid.is_empty() {
            e.insert(
                "application-identifier".into(),
                plist::Value::String(format!("{team}.{ext_bid}")),
            );
        }
    }
    if let Some(plist::Value::Array(groups)) = ents.get("keychain-access-groups") {
        if !old_main_bid.is_empty() && !new_main_bid.is_empty() && new_main_bid != old_main_bid {
            let prefix = format!("{team}.{old_main_bid}");
            let new_groups: Vec<plist::Value> = groups
                .iter()
                .map(|g| {
                    if let Some(gs) = g.as_string() {
                        if gs.starts_with(&prefix) {
                            return plist::Value::String(format!(
                                "{team}.{new_main_bid}{}",
                                &gs[prefix.len()..]
                            ));
                        }
                    }
                    g.clone()
                })
                .collect();
            e.insert("keychain-access-groups".into(), plist::Value::Array(new_groups));
        }
    }
    e
}

fn safe_join(dest: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.starts_with('/') || name.starts_with('\\') {
        return Err(Error(format!("IPA 含非法绝对路径成员，已拒绝: {name:?}")));
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(Error(format!("IPA 含盘符路径成员，已拒绝: {name:?}")));
    }
    let normalized = name.replace('\\', "/");
    let mut target = dest.to_path_buf();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(p) => target.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(Error(format!("IPA 含 .. 路径成员，已拒绝: {name:?}")));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(Error(format!("IPA 含非法绝对路径成员，已拒绝: {name:?}")));
            }
        }
    }
    Ok(target)
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn unzip_preserve(src_ipa: &str, dest_dir: &Path) -> Result<()> {
    let dest = std::fs::canonicalize(dest_dir)?;
    let file = std::fs::File::open(src_ipa)?;
    let mut z = zip::ZipArchive::new(file)?;
    let mut links: Vec<(PathBuf, String, String)> = Vec::new();
    for i in 0..z.len() {
        let mut info = z.by_index(i)?;
        let name = info.name().to_string();
        let target = safe_join(&dest, &name)?;
        let mode = info.unix_mode().unwrap_or(0);
        let is_symlink = (mode & 0o170000) == 0o120000;
        if is_symlink {
            let mut buf = Vec::new();
            info.read_to_end(&mut buf)?;
            links.push((target, name, String::from_utf8_lossy(&buf).to_string()));
            continue;
        }
        if info.is_dir() || name.ends_with('/') {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&target)?;
        std::io::copy(&mut info, &mut out)?;
        drop(out);
        if mode & 0o777 != 0 {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode & 0o777));
            }
        }
    }
    for (target, name, link_target) in links {
        if link_target.starts_with('/') {
            return Err(Error(format!("IPA 内符号链接指向绝对路径，已拒绝: {name} -> {link_target}")));
        }
        let parent = target.parent().unwrap_or(&dest).to_path_buf();
        let mut resolved = parent.clone();
        for comp in Path::new(&link_target).components() {
            match comp {
                Component::Normal(p) => resolved.push(p),
                Component::CurDir => {}
                Component::ParentDir => {
                    resolved.pop();
                }
                _ => {
                    return Err(Error(format!("IPA 内符号链接越界，已拒绝: {name} -> {link_target}")));
                }
            }
        }
        if !resolved.starts_with(&dest) {
            return Err(Error(format!("IPA 内符号链接越界，已拒绝: {name} -> {link_target}")));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if target.symlink_metadata().is_ok() {
            return Err(Error(format!("IPA 内符号链接位置已被占用，已拒绝: {name}")));
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&link_target, &target)?;
    }
    Ok(())
}

fn zip_preserve(src_dir: &Path, dest_ipa: &str) -> Result<()> {
    use zip::write::SimpleFileOptions;
    let file = std::fs::File::create(dest_ipa)?;
    let mut zw = zip::ZipWriter::new(file);
    fn walk(
        zw: &mut zip::ZipWriter<std::fs::File>,
        root: &Path,
        dir: &Path,
        rel_prefix: &str,
    ) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .collect();
        entries.sort_by_key(|e| e.file_name());
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for e in entries {
            let p = e.path();
            let meta = std::fs::symlink_metadata(&p)?;
            if meta.is_dir() {
                dirs.push((p, e.file_name()));
            } else {
                files.push((p, e.file_name()));
            }
        }
        for (p, name) in dirs {
            let name_s = name.to_string_lossy().to_string();
            let rel = if rel_prefix.is_empty() {
                name_s.clone()
            } else {
                format!("{rel_prefix}/{name_s}")
            };
            if rel.starts_with("_cdtk_") || rel.split('/').any(|c| c.starts_with("_cdtk_")) {
                continue;
            }
            let opts = SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .unix_permissions(0o755);
            zw.add_directory(format!("{rel}/"), opts)?;
            walk(zw, root, &p, &rel)?;
        }
        for (p, name) in files {
            let name_s = name.to_string_lossy().to_string();
            let rel = if rel_prefix.is_empty() {
                name_s.clone()
            } else {
                format!("{rel_prefix}/{name_s}")
            };
            if rel.starts_with("_cdtk_") || rel.split('/').any(|c| c.starts_with("_cdtk_")) {
                continue;
            }
            let meta = std::fs::symlink_metadata(&p)?;
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&p)?;
                let opts = SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored)
                    .unix_permissions(0o777);
                zw.start_file(&rel, opts)?;
                zw.write_all(target.to_string_lossy().as_bytes())?;
            } else {
                #[cfg(unix)]
                let perms = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o777
                };
                #[cfg(not(unix))]
                let perms = 0o644u32;
                let opts = SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .unix_permissions(perms);
                zw.start_file(&rel, opts)?;
                let mut f = std::fs::File::open(&p)?;
                std::io::copy(&mut f, zw)?;
            }
        }
        Ok(())
    }
    let canonical_root = std::fs::canonicalize(src_dir)?;
    walk(&mut zw, &canonical_root, &canonical_root, "")?;
    zw.finish()?;
    Ok(())
}

fn nested_bundles(app: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                let fname = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                if fname.ends_with(".appex") || fname.ends_with(".app") {
                    if let Ok(rel) = p.strip_prefix(root) {
                        out.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
                walk(root, &p, out);
            }
        }
    }
    let mut out = Vec::new();
    for sub in ["PlugIns", "Watch"] {
        let d = app.join(sub);
        if d.is_dir() {
            walk(app, &d, &mut out);
        }
    }
    out.sort();
    out
}

fn sign_ipa_rcodesign(
    ctx: &mut Ctx,
    src_ipa: &str,
    dest_ipa: &str,
    assets: &Assets,
    bundle_id: Option<&str>,
    app_name: Option<&str>,
) -> Result<()> {
    let rc = find_rcodesign().ok_or_else(|| Error("未找到 rcodesign".into()))?;
    let prof = load_profile_plist(&assets.prov)?;
    let prof_d = prof
        .as_dictionary()
        .ok_or_else(|| Error("描述文件格式不正确".into()))?;
    let ents_val = prof_d.get("Entitlements");
    let Some(ents) = ents_val.and_then(|v| v.as_dictionary()) else {
        return Err(Error("描述文件里没有 Entitlements，无法签名".into()));
    };
    if ents.is_empty() {
        return Err(Error("描述文件里没有 Entitlements，无法签名".into()));
    }
    let td = std::env::temp_dir().join(format!("cdtk_rcsign_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&td)?;
    let _guard = TempDirGuard(td.clone());
    unzip_preserve(src_ipa, &td)?;
    let payload = td.join("Payload");
    let mut apps: Vec<PathBuf> = std::fs::read_dir(&payload)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("app"))
        .collect();
    apps.sort();
    let Some(app) = apps.first().cloned() else {
        return Err(Error("IPA 结构不对：缺少 Payload/*.app".into()));
    };
    let info_path = app.join("Info.plist");
    let info_bytes = std::fs::read(&info_path)?;
    let mut info_val = plist_from_bytes(&info_bytes)?;
    let old_bid = info_val
        .as_dictionary()
        .and_then(|d| pstr(d, "CFBundleIdentifier"))
        .unwrap_or_default();
    let mut dirty = false;
    if let Some(d) = info_val.as_dictionary_mut() {
        if let Some(new_bid) = bundle_id {
            if new_bid != old_bid {
                d.insert("CFBundleIdentifier".into(), plist::Value::String(new_bid.to_string()));
                dirty = true;
            }
        }
        if let Some(nm) = app_name {
            d.insert("CFBundleDisplayName".into(), plist::Value::String(nm.to_string()));
            d.insert("CFBundleName".into(), plist::Value::String(nm.to_string()));
            dirty = true;
        }
    }
    if dirty {
        std::fs::write(&info_path, plist_to_binary(&info_val)?)?;
        let cur = info_val
            .as_dictionary()
            .and_then(|d| pstr(d, "CFBundleIdentifier"))
            .unwrap_or_default();
        let _ = writeln!(ctx.out, "🔧 已改写 Info.plist：{old_bid} -> {cur}");
    }
    std::fs::copy(&assets.prov, app.join("embedded.mobileprovision"))?;

    let main_ent = td.join("_cdtk_ent_main.plist");
    std::fs::write(&main_ent, plist_to_xml(&plist::Value::Dictionary(ents.clone()))?)?;
    let pem_path = td.join("_cdtk_signing.pem");
    crate::util::export_p12_pem(&assets.p12, &assets.pwd, &pem_path.to_string_lossy())?;

    let nested = nested_bundles(&app);
    if !nested.is_empty() {
        let _ = writeln!(
            ctx.out,
            "📦 检测到 {} 个嵌套 bundle：同步改前缀 + 按 profile 分配 entitlements",
            nested.len()
        );
    }
    let mut ent_paths: Vec<(String, PathBuf)> = Vec::new();
    for rel in &nested {
        let nb = app.join(rel);
        let nb_info_path = nb.join("Info.plist");
        if !nb_info_path.exists() {
            let _ = writeln!(ctx.err, "   ⚠️ {rel} 没有 Info.plist，跳过");
            continue;
        }
        let nb_val = plist_from_bytes(&std::fs::read(&nb_info_path)?)?;
        let old_ext_bid = nb_val
            .as_dictionary()
            .and_then(|d| pstr(d, "CFBundleIdentifier"))
            .unwrap_or_default();
        let mut new_ext_bid = old_ext_bid.clone();
        if let Some(new_bid) = bundle_id {
            if !old_bid.is_empty() && old_ext_bid.starts_with(&old_bid) {
                new_ext_bid = format!("{new_bid}{}", &old_ext_bid[old_bid.len()..]);
            }
        }
        if new_ext_bid != old_ext_bid {
            let mut nv = nb_val.clone();
            if let Some(d) = nv.as_dictionary_mut() {
                d.insert(
                    "CFBundleIdentifier".into(),
                    plist::Value::String(new_ext_bid.clone()),
                );
            }
            std::fs::write(&nb_info_path, plist_to_binary(&nv)?)?;
            let _ = writeln!(ctx.out, "   🔧 {rel}: {old_ext_bid} -> {new_ext_bid}");
        }
        let ent_n = td.join(format!("_cdtk_ent_{}.plist", rel.replace('/', "_")));
        let ext_ents = ext_entitlements(
            ents,
            &old_bid,
            bundle_id.unwrap_or(&old_bid),
            &new_ext_bid,
        );
        std::fs::write(&ent_n, plist_to_xml(&plist::Value::Dictionary(ext_ents))?)?;
        std::fs::copy(&assets.prov, nb.join("embedded.mobileprovision"))?;
        ent_paths.push((rel.clone(), ent_n));
    }

    let _ = writeln!(ctx.out, "✍️  正在使用 rcodesign 进行代码签名...");
    let mut cmd = std::process::Command::new(&rc);
    cmd.arg("sign")
        .arg("--pem-source")
        .arg(&pem_path)
        .arg("--entitlements-xml-file")
        .arg(&main_ent);
    for (rel, p) in &ent_paths {
        cmd.arg("--entitlements-xml-file")
            .arg(format!("{rel}:{}", p.to_string_lossy()));
    }
    cmd.arg(&app);
    let res = cmd.output().map_err(|e| Error(format!("执行 rcodesign 失败: {e}")))?;
    if !res.status.success() {
        let text = String::from_utf8_lossy(if res.stderr.is_empty() { &res.stdout } else { &res.stderr }).trim().to_string();
        let tail: Vec<&str> = text.lines().rev().take(6).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        return Err(Error(format!("rcodesign 签名失败: {}", tail.join(" | "))));
    }
    zip_preserve(&td, dest_ipa)?;
    let base = Path::new(dest_ipa)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let _ = writeln!(ctx.out, "✅ 签名成功（rcodesign）！生成合规安装包: {base}");
    Ok(())
}

fn sign_ipa(
    ctx: &mut Ctx,
    src_ipa: &str,
    dest_ipa: &str,
    assets: &Assets,
    bundle_id: Option<&str>,
    app_name: Option<&str>,
) -> Result<()> {
    let Some(zsign) = find_zsign() else {
        if find_rcodesign().is_some() {
            let _ = writeln!(ctx.out, "ℹ️  未找到 zsign，自动回退到 rcodesign 签名后端");
            return sign_ipa_rcodesign(ctx, src_ipa, dest_ipa, assets, bundle_id, app_name);
        }
        return Err(Error(
            "未找到签名器：请安装 zsign（apk add zsign）或 rcodesign\n  rcodesign: https://github.com/indygreg/apple-platform-rs/releases".into(),
        ));
    };
    let _ = writeln!(ctx.out, "✍️  正在使用证书进行代码签名...");
    if !assets.pwd.is_empty() {
        let _ = writeln!(
            ctx.err,
            "⚠️  注意：zsign 只接受命令行密码，本机进程列表可能短暂看到该参数。"
        );
    }
    let mut cmd = std::process::Command::new(&zsign);
    cmd.arg("-k")
        .arg(&assets.p12)
        .arg("-p")
        .arg(&assets.pwd)
        .arg("-m")
        .arg(&assets.prov)
        .arg("-o")
        .arg(dest_ipa);
    if let Some(b) = bundle_id {
        cmd.arg("-b").arg(b);
    }
    if let Some(n) = app_name {
        cmd.arg("-n").arg(n);
    }
    cmd.arg(src_ipa);
    let res = cmd.output().map_err(|e| Error(format!("执行 zsign 失败: {e}")))?;
    if !res.status.success() {
        let text = String::from_utf8_lossy(if res.stderr.is_empty() { &res.stdout } else { &res.stderr }).to_string();
        return Err(Error(format!("zsign 签名失败: {}", text.trim())));
    }
    let base = Path::new(dest_ipa)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let _ = writeln!(ctx.out, "✅ 签名成功！生成合规安装包: {base}");
    Ok(())
}

async fn streaming_install(
    ctx: &mut Ctx,
    ip: &mut InstallProxy,
    rsd: &crate::rsd::Rsd,
    ipa_path: &str,
) -> Result<String> {
    let mut afc = open_media_afc(rsd).await?;
    let name = Path::new(ipa_path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "app.ipa".into());
    let remote = format!("/PublicStaging/{name}");
    let size_mb = std::fs::metadata(ipa_path).map(|m| m.len()).unwrap_or(0) as f64 / 1e6;
    let _ = writeln!(
        ctx.out,
        "📤 流式上传 {size_mb:.1} MB → {remote}（不占内存）…"
    );
    afc.push(ipa_path, &remote).await?;
    let _ = writeln!(ctx.out, "📦 上传完成，开始安装…");
    let res = ip.send_package("Install", plist::Dictionary::new(), &remote).await;
    let _ = afc.remove(&remote).await;
    res?;
    Ok("Install(AFC 流式上传)".into())
}

async fn push_install(
    ctx: &mut Ctx,
    ip: &mut InstallProxy,
    rsd: &crate::rsd::Rsd,
    ipa_path: &str,
) -> Result<String> {
    // Rust 版统一走 AFC 流式上传 + PackagePath 安装（避免整包读入内存）。
    streaming_install(ctx, ip, rsd, ipa_path).await
}

async fn cmd_install(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(
        args,
        &["-y", "--yes", "-s", "--sign", "--no-sign"],
        &[
            "-b",
            "--bundle-id",
            "-n",
            "--name",
            "--cert",
            "--prov",
            "-p",
            "--password",
        ],
    )
    .map_err(Error)?;
    let Some(ipa_arg) = p.pos.first().cloned() else {
        return Err(Error("用法: cdtk-install install <ipa> -y [选项]".into()));
    };
    if !p.has(&["-y", "--yes"]) {
        let _ = writeln!(ctx.out, "🛑 [安全阻断] 准备向系统推送安装应用: {ipa_arg}");
        let _ = writeln!(ctx.out, "   警告：安装应用可能覆盖已有应用沙盒数据或引入外部二进制！");
        let _ = writeln!(ctx.out, "   为确保安全，此高危操作必须显式追加 -y / --yes 参数方可执行。");
        return Ok(1);
    }
    let ipa_path = std::fs::canonicalize(&ipa_arg)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ipa_arg.clone());
    let sign_flag = p.has(&["-s", "--sign"]);
    let no_sign = p.has(&["--no-sign"]);
    if sign_flag && no_sign {
        let _ = writeln!(ctx.err, "❌ --sign 与 --no-sign 不能同时使用。");
        return Ok(1);
    }
    if !Path::new(&ipa_path).exists() {
        let _ = writeln!(ctx.err, "❌ 找不到安装包: {ipa_path}");
        return Ok(1);
    }
    let info = inspect_ipa(&ipa_path)?;
    let orig_bid = info.bid.clone();
    let base = Path::new(&ipa_path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let _ = writeln!(
        ctx.out,
        "📦 目标安装包: {base} (原BundleID: {})",
        if orig_bid.is_empty() { "未知" } else { &orig_bid }
    );
    let mut final_ipa = ipa_path.clone();
    let mut tmp_signed: Option<String> = None;
    let mut need_sign = sign_flag;
    if !no_sign && !info.has_signature {
        need_sign = true;
    }
    let bundle_arg = p.get(&["-b", "--bundle-id"]);
    let name_arg = p.get(&["-n", "--name"]);
    if !need_sign && (bundle_arg.is_some() || name_arg.is_some()) {
        let _ = writeln!(ctx.err, "❌ 已带签名的 IPA 无法在不重签的情况下改 Bundle ID / 显示名。");
        let _ = writeln!(ctx.err, "   请加 -s/--sign 强制重签，或去掉 -b / -n 后重试。");
        return Ok(1);
    }
    if let Ok(meta) = std::fs::metadata(&ipa_path) {
        if meta.len() > 1_200_000_000 {
            let _ = writeln!(
                ctx.err,
                "⚠️  IPA 体积 {:.2} GB：上传与安装耗时较长，请确保设备可用存储空间充足并保持解锁亮屏。",
                meta.len() as f64 / 1e9
            );
        }
    }
    if need_sign {
        let assets = find_signing_assets(ctx, p.get(&["--cert"]), p.get(&["--prov"]), p.get(&["-p", "--password"]))?;
        let Some(assets) = assets else {
            let _ = writeln!(ctx.err, "❌ 错误：需要签名但未找到有效的 P12 证书与 Provision 描述文件！");
            let _ = writeln!(ctx.err, "   请指定 --cert / --prov / --password 参数，或设置 CDTK_SIGN_* 环境变量。");
            return Ok(1);
        };
        let tmp = std::env::temp_dir().join(format!("cdtk_signed_{}.ipa", uuid::Uuid::new_v4().simple()));
        let tmp_str = tmp.to_string_lossy().to_string();
        match sign_ipa(ctx, &ipa_path, &tmp_str, &assets, bundle_arg.as_deref(), name_arg.as_deref()) {
            Ok(()) => {
                final_ipa = tmp_str.clone();
                tmp_signed = Some(tmp_str);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                let _ = writeln!(ctx.err, "❌ 签名失败: {e}");
                return Ok(1);
            }
        }
    }
    let result: Result<i32> = async {
        let _ = writeln!(ctx.out, "🚀 正在通过 CoreDevice RSD 隧道建立 installation_proxy 会话...");
        let sess = ctx.connect(None).await?;
        let mut ip = InstallProxy::connect(&sess.rsd).await?;
        let fbase = Path::new(&final_ipa)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let _ = writeln!(ctx.out, "⚡ 正在向系统发送安装指令 (Stream: {fbase})...");
        let method = push_install(ctx, &mut ip, &sess.rsd, &final_ipa).await?;
        let expect_bid = bundle_arg.clone().or_else(|| inspect_ipa(&final_ipa).ok().map(|i| i.bid).filter(|s| !s.is_empty()));
        let apps = match get_apps_filtered(&mut ip, "User", None).await {
            Ok(a) => a,
            Err(e) => {
                let _ = writeln!(ctx.out, "🎉 安装指令已提交（{method}），但校验查询失败: {e}");
                let _ = writeln!(ctx.out, "   请用 cdtk-install list 复核。");
                return Ok(0);
            }
        };
        if let Some(bid) = expect_bid {
            if let Some(meta) = apps.get(&bid).and_then(|v| v.as_dictionary()) {
                let ver = pstr(meta, "CFBundleShortVersionString").unwrap_or_default();
                let _ = writeln!(
                    ctx.out,
                    "🎉 安装完成（{method}），{bid} v{ver} 已出现在设备应用列表"
                );
                let _ = writeln!(ctx.out, "✨ 应用已成功部署至 iOS 系统桌面。");
                return Ok(0);
            } else {
                let _ = writeln!(
                    ctx.out,
                    "⚠️  安装指令已提交（{method}），但应用列表里没查到 {bid}。"
                );
                let _ = writeln!(ctx.out, "   可能仍在后台安装，请稍后用 cdtk-install list 复核。");
                return Ok(2);
            }
        } else {
            let _ = writeln!(
                ctx.out,
                "🎉 安装指令已提交（{method}），但无法从 IPA 解析出 Bundle ID，跳过校验。"
            );
        }
        Ok(0)
    }
    .await;
    if let Some(tmp) = tmp_signed {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

async fn cmd_uninstall(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-y", "--yes"], &[]).map_err(Error)?;
    let Some(bid) = p.pos.first().cloned() else {
        return Err(Error("用法: cdtk-install uninstall <bundle_id> -y".into()));
    };
    if !p.has(&["-y", "--yes"]) {
        let _ = writeln!(ctx.out, "🛑 [安全阻断] 准备从系统彻底卸载应用: {bid}");
        let _ = writeln!(ctx.out, "   警告：卸载应用将彻底清除其沙盒内的全部本地数据且不可逆！");
        let _ = writeln!(ctx.out, "   为确保安全，此高危操作必须显式追加 -y / --yes 参数方可执行。");
        return Ok(1);
    }
    let _ = writeln!(ctx.out, "🗑️  准备卸载应用: {bid}");
    let sess = ctx.connect(None).await?;
    let mut ip = InstallProxy::connect(&sess.rsd).await?;
    let _ = writeln!(ctx.out, "⚡ 正在向系统发送卸载请求...");
    ip.uninstall(&bid).await?;
    match get_apps_filtered(&mut ip, "Any", None).await {
        Ok(apps) => {
            if apps.contains_key(&bid) {
                let _ = writeln!(
                    ctx.out,
                    "⚠️  卸载指令已发送，但 {bid} 仍在应用列表中（受系统管理？或正在移除）"
                );
                Ok(2)
            } else {
                let _ = writeln!(ctx.out, "✅ 卸载完成：{bid} 已不在设备应用列表中。");
                Ok(0)
            }
        }
        Err(e) => {
            let _ = writeln!(ctx.out, "⚠️  卸载指令已发送，但校验查询失败: {e}；请用 cdtk-install list 复核。");
            Ok(0)
        }
    }
}