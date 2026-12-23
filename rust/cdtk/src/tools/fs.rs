//! cdtk-fs: iOS 原生媒体分区 (AFC) 与应用沙盒 (HouseArrest) 文件管理。

use std::io::Write;
use std::path::Path;

use super::{has_help, ArgParser, Ctx};
use crate::afc::{open_app_afc, open_media_afc, Afc};
use crate::error::{Error, Result};

const HELP: &str = "用法: cdtk-fs <目标> <命令> [参数]

目标:
  media <命令> ...       管理 iOS 系统媒体分区
      ls [path]                      列出目录 (默认 /)
      cat <path>                     输出文件内容
      pull <remote_path> <local_path> 下载文件
  app <命令> ...         穿透第三方应用沙盒容器 (Documents/Library)
      ls <bundle_id> [path]          列出沙盒目录
      cat <bundle_id> <remote_path>  输出文件内容
      pull <bundle_id> <remote_path> <local_path>  导出文件
      push <bundle_id> <local_path> <remote_path> [--no-backup]  写入文件
      put <bundle_id> <remote_path> [--text 内容] [--no-backup] 写 stdin/文本
      mkdir <bundle_id> <remote_path> 创建目录
      rm <bundle_id> <remote_path> [--recursive] 删除文件/目录

注意: rm 属于不可逆操作，需要 CDTK_CONFIRM=yes 才会执行。
";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() || has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(if args.is_empty() { 2 } else { 0 });
    }
    let target = args[0].as_str();
    let rest = &args[1..];
    if rest.is_empty() {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(2);
    }
    let cmd = rest[0].as_str();
    let cargs = &rest[1..];
    match (target, cmd) {
        ("media", "ls") => media_ls(ctx, cargs).await,
        ("media", "cat") => media_cat(ctx, cargs).await,
        ("media", "pull") => media_pull(ctx, cargs).await,
        ("app", "ls") => app_ls(ctx, cargs).await,
        ("app", "cat") => app_cat(ctx, cargs).await,
        ("app", "pull") => app_pull(ctx, cargs).await,
        ("app", "push") => app_push(ctx, cargs).await,
        ("app", "put") => app_put(ctx, cargs).await,
        ("app", "mkdir") => app_mkdir(ctx, cargs).await,
        ("app", "rm") => app_rm(ctx, cargs).await,
        _ => Err(Error(format!("未知 fs 命令: {target} {cmd}\n\n{HELP}"))),
    }
}

fn validate_bundle_id(bid: &str) -> Result<()> {
    let ok = !bid.is_empty()
        && bid.split('.').count() >= 2
        && bid.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    if !ok {
        return Err(Error(format!(
            "Bundle ID 不合法: {bid:?}（应形如 com.example.app）"
        )));
    }
    Ok(())
}

async fn remote_kind(svc: &mut Afc, remote: &str) -> (String, Option<String>) {
    match svc.stat(remote).await {
        Ok(st) => {
            let kind = if st.get("st_ifmt").and_then(|v| v.as_string()) == Some("S_IFDIR") {
                "dir"
            } else {
                "file"
            };
            (kind.to_string(), None)
        }
        Err(e) => ("unknown".to_string(), Some(e.to_string())),
    }
}

fn local_target(local_path: &str, remote_path: &str) -> Result<String> {
    let name = remote_path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if name.is_empty() {
        return Err(Error(format!(
            "目标路径看起来是目录，不支持整目录导出: {remote_path}"
        )));
    }
    let is_dir = Path::new(local_path).is_dir();
    let mut dst = local_path.to_string();
    if is_dir || local_path.ends_with('/') {
        if Path::new(local_path).exists() && !Path::new(local_path).is_dir() {
            return Err(Error(format!("本地路径是文件却以 / 结尾: {local_path}")));
        }
        dst = Path::new(local_path).join(name).to_string_lossy().to_string();
    }
    if let Some(parent) = Path::new(&dst).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(dst)
}

async fn report_export(ctx: &mut Ctx, svc: &mut Afc, local_path: &str, remote_path: &str) -> Result<i32> {
    let want = svc
        .stat(remote_path)
        .await
        .ok()
        .and_then(|st| st.get("st_size").and_then(|v| v.as_string()).and_then(|s| s.parse::<u64>().ok()));
    if !Path::new(local_path).is_file() {
        let _ = writeln!(
            ctx.err,
            "❌ 导出失败：目标不是文件: {local_path}"
        );
        return Ok(1);
    }
    let got = std::fs::metadata(local_path).map(|m| m.len()).unwrap_or(0);
    match want {
        Some(w) if w != got => {
            let _ = writeln!(
                ctx.err,
                "❌ 导出不完整：本地 {got} 字节，远端 {w} 字节"
            );
            Ok(1)
        }
        Some(_) => {
            let _ = writeln!(ctx.out, "✅ 导出成功！保存至本地: {local_path} ({got} 字节)");
            Ok(0)
        }
        None => {
            let _ = writeln!(
                ctx.out,
                "⚠️  导出完成但无法校验大小（远端 stat 失败）：{local_path} ({got} 字节)"
            );
            Ok(0)
        }
    }
}

async fn pull_common(
    ctx: &mut Ctx,
    svc: &mut Afc,
    remote_path: &str,
    local_path: &str,
) -> Result<i32> {
    let (kind, err) = remote_kind(svc, remote_path).await;
    if kind == "dir" {
        let _ = writeln!(ctx.err, "❌ 这是目录，不支持整目录导出: {remote_path}");
        return Ok(1);
    }
    if kind == "unknown" {
        let _ = writeln!(
            ctx.err,
            "❌ 无法确认远端是文件还是目录（stat 失败: {}）；为免误触发递归下载，已中止。",
            err.unwrap_or_default()
        );
        return Ok(1);
    }
    let dst = local_target(local_path, remote_path)?;
    let part = format!("{dst}.part");
    let res = svc.pull(remote_path, &part).await;
    if let Err(e) = res {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &dst)?;
    report_export(ctx, svc, &dst, remote_path).await
}

async fn print_listing(
    ctx: &mut Ctx,
    svc: &mut Afc,
    target_path: &str,
    header: &str,
) -> Result<()> {
    let items = svc.listdir(target_path).await?;
    let _ = writeln!(ctx.out, "\n{header} (共 {} 项)", items.len());
    let _ = writeln!(ctx.out, "{}", "-".repeat(55));
    let mut sorted = items;
    sorted.sort();
    for item in sorted {
        let full = if target_path != "/" {
            format!("{}/{}", target_path.trim_end_matches('/'), item)
        } else {
            format!("/{item}")
        };
        match svc.stat(&full).await {
            Ok(st) => {
                let is_dir = st.get("st_ifmt").and_then(|v| v.as_string()) == Some("S_IFDIR");
                let size = st
                    .get("st_size")
                    .and_then(|v| v.as_string())
                    .unwrap_or_else(|| "0".into());
                let icon = if is_dir { "📁" } else { "📄" };
                let tail = if is_dir {
                    "<DIR>".to_string()
                } else {
                    format!("{size} B")
                };
                let _ = writeln!(ctx.out, " {icon}  {item:<32} {tail}");
            }
            Err(e) => {
                let _ = writeln!(ctx.out, " ❓  {item:<32} (stat 失败: {e})");
            }
        }
    }
    let _ = writeln!(ctx.out, "{}", "-".repeat(55));
    Ok(())
}

async fn media_ls(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 连接 iOS 原生媒体分区 (AFC)...");
    let path = args.first().cloned().unwrap_or_else(|| "/".into());
    let sess = ctx.connect(None).await?;
    let mut afc = open_media_afc(&sess.rsd).await?;
    print_listing(ctx, &mut afc, &path, &format!("📂 媒体分区目录: {path}")).await?;
    Ok(0)
}

async fn media_cat(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let Some(path) = args.first() else {
        return Err(Error("用法: cdtk-fs media cat <path>".into()));
    };
    let sess = ctx.connect(None).await?;
    let mut afc = open_media_afc(&sess.rsd).await?;
    let data = afc.get_file_contents(path).await?;
    ctx.out.write_all(&data)?;
    ctx.out.flush()?;
    Ok(0)
}

async fn media_pull(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.len() < 2 {
        return Err(Error("用法: cdtk-fs media pull <remote_path> <local_path>".into()));
    }
    let _ = writeln!(
        ctx.out,
        "⚡ 正在从媒体分区导出文件: {} -> {}...",
        args[0], args[1]
    );
    let sess = ctx.connect(None).await?;
    let mut afc = open_media_afc(&sess.rsd).await?;
    pull_common(ctx, &mut afc, &args[0], &args[1]).await
}

async fn app_ls(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() {
        return Err(Error("用法: cdtk-fs app ls <bundle_id> [path]".into()));
    }
    let bid = args[0].clone();
    let _ = writeln!(ctx.out, "⚡ 正在穿透应用沙盒: {bid}...");
    validate_bundle_id(&bid)?;
    let sess = ctx.connect(None).await?;
    let (mut h, mode) = open_app_afc(&sess.rsd, &bid).await?;
    let default_path = if mode == "container" { "/" } else { "/Documents" };
    let target_path = args.get(1).cloned().unwrap_or_else(|| default_path.to_string());
    print_listing(
        ctx,
        &mut h,
        &target_path,
        &format!("📂 沙盒目录 [{mode}]: {target_path}"),
    )
    .await?;
    Ok(0)
}

async fn app_pull(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.len() < 3 {
        return Err(Error(
            "用法: cdtk-fs app pull <bundle_id> <remote_path> <local_path>".into(),
        ));
    }
    let bid = args[0].clone();
    let _ = writeln!(
        ctx.out,
        "⚡ 正在从应用沙盒导出: {bid}:{} -> {}...",
        args[1], args[2]
    );
    validate_bundle_id(&bid)?;
    let sess = ctx.connect(None).await?;
    let (mut h, _) = open_app_afc(&sess.rsd, &bid).await?;
    pull_common(ctx, &mut h, &args[1], &args[2]).await
}

async fn app_cat(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.len() < 2 {
        return Err(Error(
            "用法: cdtk-fs app cat <bundle_id> <remote_path>".into(),
        ));
    }
    let bid = args[0].clone();
    validate_bundle_id(&bid)?;
    let sess = ctx.connect(None).await?;
    let (mut h, _) = open_app_afc(&sess.rsd, &bid).await?;
    let data = h.get_file_contents(&args[1]).await?;
    ctx.out.write_all(&data)?;
    ctx.out.flush()?;
    Ok(0)
}

const PROTECTED: &[&str] = &["/", "/Documents", "/Library", "/tmp", "/SystemData"];

fn check_writable(remote_path: &str) -> Result<String> {
    let normalized = format!("/{}", remote_path.trim_matches('/'));
    if PROTECTED.contains(&normalized.as_str()) || PROTECTED.contains(&remote_path.trim_end_matches('/')) {
        return Err(Error(format!("拒绝写入受保护的容器路径: {remote_path}")));
    }
    Ok(remote_path.to_string())
}

async fn write_sandbox<R: tokio::io::AsyncRead + Unpin>(
    ctx: &mut Ctx,
    bid: &str,
    remote_path: &str,
    size_hint: Option<u64>,
    reader: R,
    no_backup: bool,
) -> Result<i32> {
    let remote = check_writable(remote_path)?;
    let size_label = match size_hint {
        Some(n) => format!("{n} B"),
        None => "流式".to_string(),
    };
    let _ = writeln!(ctx.err, "⚡ 写入应用沙盒: {bid}:{remote} ({size_label})…");
    validate_bundle_id(bid)?;
    let sess = ctx.connect(None).await?;
    let (mut h, _) = open_app_afc(&sess.rsd, bid).await?;
    let (kind, _) = remote_kind(&mut h, &remote).await;
    if kind == "dir" {
        let _ = writeln!(ctx.err, "❌ 远端是目录，拒绝覆盖");
        return Ok(1);
    }
    let mut backup: Option<String> = None;
    if kind == "file" && !no_backup {
        // 原内容流式备份到 /tmp，不整读进内存。
        let base = remote.rsplit('/').next().unwrap_or("file");
        let ts = crate::util::now_unix_i64();
        let bak = format!("/tmp/cdtk-backup-{base}-{ts}.bak");
        match h.pull(&remote, &bak).await {
            Ok(_) => backup = Some(bak),
            Err(e) => {
                let _ = writeln!(ctx.err, "⚠️  无法备份原内容（继续写入）: {e}");
            }
        }
    }
    let (written, expect_hash) = h.write_stream(&remote, reader).await?;
    let (back_size, back_hash) = h.sha256_remote(&remote).await?;
    let ok = back_size == written && back_hash == expect_hash;
    let _ = writeln!(
        ctx.out,
        "{} 写入完成，回读 {}",
        if ok { "✅" } else { "⚠️" },
        if ok { "一致" } else { "不一致" }
    );
    if let Some(b) = backup {
        let _ = writeln!(ctx.out, "📦 原内容备份: {b}");
    }
    Ok(if ok { 0 } else { 1 })
}

async fn app_push(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--no-backup"], &[]).map_err(Error)?;
    if p.pos.len() < 3 {
        return Err(Error(
            "用法: cdtk-fs app push <bundle_id> <local_path> <remote_path> [--no-backup]".into(),
        ));
    }
    let local = &p.pos[1];
    let meta = match tokio::fs::metadata(local).await {
        Ok(m) if m.is_file() => m,
        _ => {
            let _ = writeln!(ctx.err, "❌ 本地文件不存在: {local}");
            return Ok(1);
        }
    };
    let file = tokio::fs::File::open(local).await?;
    let bid = p.pos[0].clone();
    let remote = p.pos[2].clone();
    let no_backup = p.has(&["--no-backup"]);
    write_sandbox(ctx, &bid, &remote, Some(meta.len()), file, no_backup).await
}

async fn app_put(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--no-backup"], &["--text"]).map_err(Error)?;
    if p.pos.len() < 2 {
        return Err(Error(
            "用法: cdtk-fs app put <bundle_id> <remote_path> [--text 内容] [--no-backup]".into(),
        ));
    }
    let bid = p.pos[0].clone();
    let remote = p.pos[1].clone();
    let no_backup = p.has(&["--no-backup"]);
    if let Some(t) = p.get(&["--text"]) {
        let bytes = t.as_bytes();
        let reader: &[u8] = bytes;
        write_sandbox(ctx, &bid, &remote, Some(bytes.len() as u64), reader, no_backup).await
    } else {
        let stdin = tokio::io::stdin();
        write_sandbox(ctx, &bid, &remote, None, stdin, no_backup).await
    }
}

async fn app_mkdir(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.len() < 2 {
        return Err(Error("用法: cdtk-fs app mkdir <bundle_id> <remote_path>".into()));
    }
    let bid = args[0].clone();
    let remote = check_writable(&args[1])?;
    validate_bundle_id(&bid)?;
    let sess = ctx.connect(None).await?;
    let (mut h, _) = open_app_afc(&sess.rsd, &bid).await?;
    h.makedirs(&remote).await?;
    let st = h.stat(&remote).await?;
    let ifmt = st.get("st_ifmt").and_then(|v| v.as_string()).unwrap_or("?");
    let _ = writeln!(ctx.out, "✅ 目录已就绪: {remote} ({ifmt})");
    Ok(0)
}

async fn app_rm(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--recursive"], &[]).map_err(Error)?;
    if p.pos.len() < 2 {
        return Err(Error(
            "用法: cdtk-fs app rm <bundle_id> <remote_path> [--recursive]".into(),
        ));
    }
    let bid = p.pos[0].clone();
    let remote = check_writable(&p.pos[1])?;
    let recursive = p.has(&["--recursive"]);
    validate_bundle_id(&bid)?;
    let sess = ctx.connect(None).await?;
    let (mut h, _) = open_app_afc(&sess.rsd, &bid).await?;
    let (kind, err) = remote_kind(&mut h, &remote).await;
    if kind == "unknown" {
        let _ = writeln!(
            ctx.err,
            "❌ 无法确认远端存在与类型（stat 失败: {}），已中止",
            err.unwrap_or_default()
        );
        return Ok(1);
    }
    if kind == "dir" && !recursive {
        let _ = writeln!(ctx.err, "❌ 这是目录；递归删除请显式加 --recursive");
        return Ok(1);
    }
    if kind == "dir" {
        h.remove_recursive(&remote).await?;
    } else {
        h.remove(&remote).await?;
    }
    let gone = !h.exists(&remote).await;
    let _ = writeln!(
        ctx.out,
        "{}",
        if gone {
            format!("✅ 已删除: {remote}")
        } else {
            format!("⚠️ 删除后仍存在: {remote}")
        }
    );
    Ok(0)
}