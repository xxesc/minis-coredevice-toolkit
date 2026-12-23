//! cdtk-ctrl: CoreDevice 原生硬件级自动化控制（launch / procs / hid-list / tap / swipe）。

use std::io::Write;
use std::time::Duration;

use super::{has_help, ArgParser, Ctx};
use crate::cored;
use crate::error::{Error, Result};
use crate::xpc::XpcValue;

const HELP: &str = "用法: cdtk-ctrl <命令> [选项]

命令:
  launch <bundle_id> [--no-kill] [-r/--reason/--op 说明] [--no-notify]
                         通过 CoreDevice 原生拉起任意 App
  procs [-f/--filter 关键字] [--apps-only|--all]
                         列出当前运行的 App 与进程
  hid-list               列出底层硬件输入设备 (触摸屏/键盘/按键)
  tap <x> <y> [--hid] [--service-id N]
                         向物理屏幕注入真实硬件触控点击
  swipe <x1> <y1> <x2> <y2> [--hid] [-d/--duration 秒] [-s/--steps N] [--service-id N]
                         向物理屏幕注入真实硬件滑动

说明: 坐标默认按原生竖屏像素换算；--hid 表示直接按 0..65535 HID 归一化值解释。
";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() || has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(if args.is_empty() { 2 } else { 0 });
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "launch" => cmd_launch(ctx, rest).await,
        "procs" => cmd_procs(ctx, rest).await,
        "hid-list" => cmd_hid_list(ctx, rest).await,
        "tap" => cmd_tap(ctx, rest).await,
        "swipe" => cmd_swipe(ctx, rest).await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

async fn cmd_launch(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--no-kill", "--no-notify"], &["-r", "--reason", "--op"])
        .map_err(Error)?;
    let Some(bundle) = p.pos.first().cloned() else {
        return Err(Error("用法: cdtk-ctrl launch <bundle_id> [--no-kill] [-r 说明] [--no-notify]".into()));
    };
    let friendly = if bundle.to_lowercase().contains("surge") {
        "Surge 网络代理".to_string()
    } else if bundle.to_lowercase().contains("minis") {
        "Minis".to_string()
    } else if bundle.to_lowercase().contains("wechat") {
        "微信".to_string()
    } else {
        let last = bundle.rsplit('.').next().unwrap_or(&bundle);
        let mut c = last.chars();
        match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => bundle.clone(),
        }
    };
    let op_desc = p.get(&["-r", "--reason", "--op"]).unwrap_or_else(|| "正在执行自动化/环境检测".into());
    if !p.has(&["--no-notify"]) {
        let _ = std::process::Command::new("apple-notification")
            .args([
                "schedule",
                "--title",
                &format!("🤖 正在操作 {friendly}"),
                "--body",
                &format!("📌 当前步骤: {op_desc}（请先勿触碰屏幕，完成后会自动弹窗提醒切回）"),
                "--after",
                "0",
            ])
            .output();
    }
    if !p.has(&["--no-kill"]) {
        let _ = writeln!(
            ctx.out,
            "🔪 默认会先强制结束该 App 的现有实例（未保存状态会丢）；要保留请加 --no-kill。"
        );
    }
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 拉起应用: {bundle}...");
    let sess = ctx.connect(None).await?;
    let opts = cored::LaunchOptions {
        terminate_existing: !p.has(&["--no-kill"]),
        ..Default::default()
    };
    let res = cored::launch_application(&sess.rsd, &bundle, &opts).await?;
    let _ = writeln!(
        ctx.out,
        "🎉 应用已成功启动！\n返回信息: {}",
        serde_json::to_string_pretty(&res.to_json()).unwrap_or_default()
    );
    Ok(0)
}

async fn cmd_procs(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--apps-only", "--all"], &["-f", "--filter"]).map_err(Error)?;
    let apps_only = p.has(&["--apps-only"]);
    let filter = p.get(&["-f", "--filter"]).map(|s| s.to_lowercase());
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 查询系统进程列表...");
    let sess = ctx.connect(None).await?;
    let procs = cored::list_processes(&sess.rsd).await?;
    if procs.is_empty() {
        let _ = writeln!(ctx.out, "⚠️ 未发现运行中的进程或系统服务无响应。");
        return Ok(0);
    }
    let _ = writeln!(
        ctx.out,
        "\n📱 当前系统共运行 {} 个进程:\n{}",
        procs.len(),
        "-".repeat(65)
    );
    let _ = writeln!(ctx.out, "{:<8} {:<10} 应用 / 执行路径", "PID", "类型");
    let _ = writeln!(ctx.out, "{}", "-".repeat(65));
    let mut count = 0;
    for pr in &procs {
        let pid = pr
            .get("processIdentifier")
            .and_then(|v| v.as_u64())
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".into());
        let url = pr
            .get("executableURL")
            .and_then(|u| u.get("relative"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let is_app = url.contains("/Applications/") || url.contains(".app/");
        if apps_only && !is_app {
            continue;
        }
        if let Some(f) = &filter {
            if !url.to_lowercase().contains(f) {
                continue;
            }
        }
        let tag = if is_app { "📱 App" } else { "⚙️ Daemon" };
        let name = if let Some(idx) = url.find(".app/") {
            url[..idx].rsplit('/').next().unwrap_or("")
        } else {
            url.rsplit('/').next().unwrap_or("")
        };
        let _ = writeln!(ctx.out, "{:<8} {:<10} {} ({})", pid, tag, name, url);
        count += 1;
    }
    let _ = writeln!(ctx.out, "{}", "-".repeat(65));
    let _ = writeln!(ctx.out, "共筛选出 {count} 个目标进程。");
    Ok(0)
}

async fn cmd_hid_list(ctx: &mut Ctx, _args: &[String]) -> Result<i32> {
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 枚举底层硬件输入设备 (HID)...");
    let sess = ctx.connect(None).await?;
    let mut hid = cored::HidService::connect(&sess.rsd).await?;
    let devices = hid.list_connected_services().await?;
    let items: Vec<XpcValue> = if let Some(a) = devices.get("connectedServices").and_then(|v| v.as_array()) {
        a.to_vec()
    } else if let Some(a) = devices.as_array() {
        a.to_vec()
    } else if let Some(d) = devices.as_dict() {
        // 某些系统把它编码成 ServiceID -> dict 的映射。
        d.iter().map(|(_, v)| v.clone()).collect()
    } else {
        Vec::new()
    };
    let _ = writeln!(
        ctx.out,
        "\n🎮 发现 {} 个底层硬件输入设备:\n{}",
        items.len(),
        "-".repeat(60)
    );
    for dev in &items {
        let sid = dev
            .get("_ServiceID")
            .and_then(|v| v.as_u64())
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".into());
        let dtype = dev
            .get("DeviceTypeHint")
            .and_then(|v| v.as_str())
            .unwrap_or("Generic")
            .to_string();
        let prod = dev
            .get("Product")
            .and_then(|v| v.as_str())
            .unwrap_or("未知")
            .to_string();
        let builtin = dev
            .get("UniversalControlBuiltIn")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let _ = writeln!(
            ctx.out,
            "  • ServiceID: {:<6} 类型: {:<12} 名称: {} {}",
            sid,
            dtype,
            prod,
            if builtin { "[内置]" } else { "" }
        );
    }
    let _ = writeln!(ctx.out, "{}", "-".repeat(60));
    Ok(0)
}

const HID_MAX: i64 = 65535;

fn display_size_from(info: &XpcValue) -> Result<(i64, i64)> {
    let displays = info
        .get("displays")
        .and_then(|d| d.as_array())
        .ok_or_else(|| Error("无法获取主屏分辨率（displays 缺失）".into()))?;
    let primary = displays
        .iter()
        .find(|d| d.get("primary").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| displays.first())
        .ok_or_else(|| Error("无法获取主屏分辨率（displays 里没有 primary）".into()))?;
    let size = primary
        .get("nativeSize")
        .ok_or_else(|| Error("主屏 nativeSize 不可用".into()))?;
    let (w, h) = if let Some(a) = size.as_array() {
        if a.len() != 2 {
            return Err(Error("主屏 nativeSize 不可用".into()));
        }
        (
            a[0].as_u64().map(|v| v as i64).or(a[0].as_f64().map(|v| v as i64)),
            a[1].as_u64().map(|v| v as i64).or(a[1].as_f64().map(|v| v as i64)),
        )
    } else {
        (
            size.get("width").and_then(|v| v.as_u64()).map(|v| v as i64),
            size.get("height").and_then(|v| v.as_u64()).map(|v| v as i64),
        )
    };
    match (w, h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Ok((w, h)),
        _ => Err(Error("主屏 nativeSize 不可用".into())),
    }
}

fn to_hid(x: i64, y: i64, size: (i64, i64)) -> Result<(i64, i64)> {
    let (w, h) = size;
    if !(0 <= x && x < w && 0 <= y && y < h) {
        return Err(Error(format!("坐标 ({x}, {y}) 超出屏幕范围 {w}x{h}")));
    }
    let hx = (((x as f64) + 0.5) * HID_MAX as f64 / w as f64).round() as i64;
    let hy = (((y as f64) + 0.5) * HID_MAX as f64 / h as f64).round() as i64;
    Ok((hx, hy))
}

async fn resolve_points(
    sess: &crate::rsd::Rsd,
    hid_mode: bool,
    points: &[(i64, i64)],
) -> Result<Vec<(u16, u16)>> {
    let mut out = Vec::new();
    if hid_mode {
        for (x, y) in points {
            if !(0..=HID_MAX).contains(x) || !(0..=HID_MAX).contains(y) {
                return Err(Error(format!("HID 坐标 ({x}, {y}) 超出范围 0..{HID_MAX}")));
            }
            out.push((*x as u16, *y as u16));
        }
        return Ok(out);
    }
    let info = cored::get_display_info(sess).await?;
    let size = display_size_from(&info)?;
    for (x, y) in points {
        let (hx, hy) = to_hid(*x, *y, size)?;
        out.push((hx as u16, hy as u16));
    }
    Ok(out)
}

fn resolve_service_id(raw: Option<String>) -> Result<u64> {
    let sid = raw
        .map(|s| s.parse::<i64>().map_err(|_| Error(format!("无效的 --service-id: {s}"))))
        .transpose()?
        .unwrap_or(cored::HID_SURFACE_MAIN_TOUCHSCREEN as i64);
    if !(1..=65535).contains(&sid) {
        return Err(Error(format!("--service-id 超出范围 1..65535: {sid}")));
    }
    Ok(sid as u64)
}

async fn cmd_tap(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--hid"], &["--service-id"]).map_err(Error)?;
    if p.pos.len() < 2 {
        return Err(Error("用法: cdtk-ctrl tap <x> <y> [--hid] [--service-id N]".into()));
    }
    let x: i64 = p.pos[0].parse().map_err(|_| Error("x 必须是整数".into()))?;
    let y: i64 = p.pos[1].parse().map_err(|_| Error("y 必须是整数".into()))?;
    let tsid = resolve_service_id(p.get(&["--service-id"]))?;
    let hid_mode = p.has(&["--hid"]);
    let _ = writeln!(
        ctx.out,
        "⚡ 正在向物理屏幕注入真实硬件触控点击: ({x}, {y})..."
    );
    let sess = ctx.connect(None).await?;
    let pts = resolve_points(&sess.rsd, hid_mode, &[(x, y)]).await?;
    let (hx, hy) = pts[0];
    let mut ts = cored::touch_session(&sess.rsd, 1).await?;
    let res: Result<bool> = async {
        ts.hid.send_touch(cored::TOUCHSCREEN_STATE_CONTACT, hx, hy, tsid, None).await?;
        tokio::time::sleep(Duration::from_millis(60)).await;
        Ok(ts.hid.send_touch(cored::TOUCHSCREEN_STATE_RELEASE, hx, hy, tsid, None).await.is_ok())
    }
    .await;
    let released = match res {
        Ok(ok) => ok,
        Err(_) => ts.hid.send_touch(cored::TOUCHSCREEN_STATE_RELEASE, hx, hy, tsid, None).await.is_ok(),
    };
    ts.finish(&sess.rsd).await;
    if !released {
        let _ = writeln!(ctx.err, "⚠️  触点释放失败，设备可能停留在按下状态");
        return Ok(1);
    }
    let _ = writeln!(ctx.out, "✅ 触控点击已注入完成！坐标: ({x}, {y})");
    Ok(0)
}

async fn cmd_swipe(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["--hid"], &["-d", "--duration", "-s", "--steps", "--service-id"])
        .map_err(Error)?;
    if p.pos.len() < 4 {
        return Err(Error(
            "用法: cdtk-ctrl swipe <x1> <y1> <x2> <y2> [--hid] [-d 秒] [-s 步数] [--service-id N]".into(),
        ));
    }
    let x1: i64 = p.pos[0].parse().map_err(|_| Error("x1 必须是整数".into()))?;
    let y1: i64 = p.pos[1].parse().map_err(|_| Error("y1 必须是整数".into()))?;
    let x2: i64 = p.pos[2].parse().map_err(|_| Error("x2 必须是整数".into()))?;
    let y2: i64 = p.pos[3].parse().map_err(|_| Error("y2 必须是整数".into()))?;
    let duration: f64 = p.get(&["-d", "--duration"]).map(|s| s.parse().unwrap_or(0.25)).unwrap_or(0.25);
    let steps_raw: i64 = p.get(&["-s", "--steps"]).and_then(|s| s.parse().ok()).unwrap_or(15);
    let tsid = resolve_service_id(p.get(&["--service-id"]))?;
    let hid_mode = p.has(&["--hid"]);
    let steps = steps_raw.max(5);
    let duration = duration.max(0.05);
    let interval = duration / steps as f64;
    let _ = writeln!(
        ctx.out,
        "⚡ 正在向物理屏幕注入真实硬件滑动: ({x1}, {y1}) -> ({x2}, {y2})..."
    );
    let sess = ctx.connect(None).await?;
    let pts = resolve_points(&sess.rsd, hid_mode, &[(x1, y1), (x2, y2)]).await?;
    let ((hx1, hy1), (hx2, hy2)) = (pts[0], pts[1]);
    let mut ts = cored::touch_session(&sess.rsd, 1).await?;
    let res: Result<()> = async {
        for i in 0..steps {
            let t = i as f64 / steps as f64;
            let cx = (hx1 as f64 + (hx2 as f64 - hx1 as f64) * t).round() as u16;
            let cy = (hy1 as f64 + (hy2 as f64 - hy1 as f64) * t).round() as u16;
            ts.hid.send_touch(cored::TOUCHSCREEN_STATE_CONTACT, cx, cy, tsid, None).await?;
            tokio::time::sleep(Duration::from_secs_f64(interval)).await;
        }
        ts.hid
            .send_touch(cored::TOUCHSCREEN_STATE_CONTACT, hx2, hy2, tsid, None)
            .await?;
        Ok(())
    }
    .await;
    let released = if res.is_ok() {
        ts.hid
            .send_touch(cored::TOUCHSCREEN_STATE_RELEASE, hx2, hy2, tsid, None)
            .await
            .is_ok()
    } else {
        // 尽力释放触点
        let ok = ts
            .hid
            .send_touch(cored::TOUCHSCREEN_STATE_RELEASE, hx2, hy2, tsid, None)
            .await
            .is_ok();
        if let Err(e) = res {
            ts.finish(&sess.rsd).await;
            return Err(e);
        }
        ok
    };
    ts.finish(&sess.rsd).await;
    if !released {
        let _ = writeln!(ctx.err, "⚠️  触点释放失败，设备可能停留在按下状态");
        return Ok(1);
    }
    let _ = writeln!(
        ctx.out,
        "✅ 硬件滑动已执行完成！耗时: {:.2}s, 步数: {}",
        duration, steps
    );
    Ok(0)
}