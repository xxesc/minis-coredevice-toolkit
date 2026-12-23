//! cdtk-diag: iOS 原生硬件诊断与系统日志（diagnostics_relay / syslog_relay）。

use std::io::Write;
use std::time::{Duration, Instant};

use super::{has_help, ArgParser, Ctx};
use crate::error::{Error, Result};
use crate::lockdown_services as ls;
use crate::rsd::Rsd;
use crate::util::{pdata, pint, pstr, plist_to_json};

const HELP: &str = "用法: cdtk-diag <命令> [参数]

命令:
  battery / hw           获取真实电池循环次数、真实物理容量与充电硬件状态
  perf                   获取系统开机时间、发热温控状态与硬件性能大盘
  log [-f/--filter 关键字] [-t/--duration 秒] [-n/--limit 条数]
                         实时捕获全系统底层控制台日志 (syslog/kernel)
";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() || has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(if args.is_empty() { 2 } else { 0 });
    }
    match args[0].as_str() {
        "battery" | "hw" => cmd_battery(ctx, &args[1..]).await,
        "perf" => cmd_perf(ctx, &args[1..]).await,
        "log" => cmd_syslog(ctx, &args[1..]).await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

struct Meta {
    name: String,
    product_type: String,
    version: String,
    region: String,
    model: String,
}

async fn get_device_metadata(rsd: &Rsd) -> Meta {
    let props = rsd.peer_info.get("Properties");
    let s = |k: &str| -> Option<String> {
        props
            .and_then(|p| p.get(k))
            .and_then(|v| match v {
                crate::xpc::XpcValue::String(s) => Some(s.clone()),
                crate::xpc::XpcValue::Int64(n) => Some(n.to_string()),
                crate::xpc::XpcValue::UInt64(n) => Some(n.to_string()),
                _ => None,
            })
    };
    let name = s("DeviceName").unwrap_or_else(|| "(设备信息不可用)".into());
    let product_type = s("ProductType").filter(|x| !x.is_empty()).unwrap_or_else(|| "iPhone".into());
    let pv = s("OSVersion").unwrap_or_else(|| rsd.product_version());
    let bv = s("BuildVersion").unwrap_or_else(|| "未知".into());
    let release = s("ReleaseType").unwrap_or_default();
    let version = if release.is_empty() {
        format!("{pv} ({bv})")
    } else {
        format!("{pv} ({bv}) {release}")
    };
    Meta {
        name,
        product_type,
        version,
        region: s("RegionInfo").unwrap_or_else(|| "未知".into()),
        model: s("ModelNumber").unwrap_or_else(|| "未知".into()),
    }
}

fn num(v: Option<&plist::Value>) -> Option<f64> {
    match v? {
        plist::Value::Integer(i) => Some(i.as_signed().map(|v| v as f64).or_else(|| i.as_unsigned().map(|u| u as f64)).unwrap_or(0.0)),
        plist::Value::Real(f) => Some(*f),
        plist::Value::String(s) => s.trim().parse().ok(),
        plist::Value::Boolean(_) => None,
        _ => None,
    }
}

fn get_any<'a>(a: &'a plist::Dictionary, b: &'a plist::Dictionary, key: &str) -> Option<&'a plist::Value> {
    a.get(key).or_else(|| b.get(key))
}

fn fmt_val(v: Option<&plist::Value>) -> String {
    match v {
        Some(plist::Value::String(s)) => s.clone(),
        Some(plist::Value::Integer(i)) => i.to_string(),
        Some(plist::Value::Real(f)) => f.to_string(),
        Some(plist::Value::Boolean(b)) => b.to_string(),
        _ => "未知".into(),
    }
}

async fn cmd_battery(ctx: &mut Ctx, _args: &[String]) -> Result<i32> {
    let _ = writeln!(ctx.out, "⚡ 正在通过 CoreDevice RSD 握手连接 iOS 硬件诊断中枢...");
    let sess = ctx.connect(None).await?;
    let meta = get_device_metadata(&sess.rsd).await;
    let mut diag = sess.rsd.start_lockdown_service(ls::DIAG_RSD_SERVICE).await?;
    let val = ls::diag_get_battery(&mut diag).await?;
    let Some(data) = val.as_dictionary() else {
        let _ = writeln!(ctx.err, "❌ 设备没有返回电池数据（诊断服务可能被系统拒绝）。");
        return Ok(1);
    };
    let bdata = data
        .get("BatteryData")
        .and_then(|v| v.as_dictionary())
        .cloned()
        .unwrap_or_default();

    let cycle = fmt_val(get_any(data, &bdata, "CycleCount"));
    let design = fmt_val(get_any(data, &bdata, "DesignCapacity"));
    let raw_max_v = bdata
        .get("NominalChargeCapacity")
        .or_else(|| data.get("NominalChargeCapacity"))
        .or_else(|| data.get("FullChargeCapacity"));
    let raw_max = fmt_val(raw_max_v);
    let cur_cap = fmt_val(get_any(data, &bdata, "CurrentCapacity"));
    let voltage = num(get_any(data, &bdata, "Voltage"))
        .or_else(|| num(data.get("AppleRawBatteryVoltage")))
        .unwrap_or(0.0);
    let is_charging = data.get("IsCharging").and_then(|v| v.as_boolean()).unwrap_or(false);
    let serial = fmt_val(get_any(data, &bdata, "Serial"));
    let temp = num(get_any(data, &bdata, "Temperature")).filter(|t| *t > 0.0);
    let temp_str = temp
        .map(|t| format!("{:.1} °C", t / 100.0))
        .unwrap_or_else(|| "未知".into());
    let adapter = data
        .get("AdapterDetails")
        .and_then(|v| v.as_dictionary())
        .cloned()
        .unwrap_or_default();
    let watts = fmt_val(adapter.get("Watts"));
    let desc = fmt_val(adapter.get("Description"));
    let volt = num(adapter.get("AdapterVoltage")).unwrap_or(0.0) / 1000.0;
    let amp = num(adapter.get("Current")).unwrap_or(0.0) / 1000.0;
    let health_pct = match (num(raw_max_v), num(get_any(data, &bdata, "DesignCapacity"))) {
        (Some(mx), Some(dc)) if dc > 0.0 => format!("{:.1}%", mx / dc * 100.0),
        _ => "未知".into(),
    };

    let _ = writeln!(ctx.out, "\n{}", "=".repeat(58));
    let _ = writeln!(ctx.out, "           🔋 iPhone 真实电池与电源硬件报告");
    let _ = writeln!(ctx.out, "{}", "=".repeat(58));
    let _ = writeln!(
        ctx.out,
        "  • 设备名称:         {} ({} | {})",
        meta.name, meta.product_type, meta.model
    );
    let _ = writeln!(ctx.out, "  • 销售区域:         {}", meta.region);
    let _ = writeln!(ctx.out, "  • 系统版本:         iOS {}", meta.version);
    let _ = writeln!(ctx.out, "  • 电池序列号:       {serial}");
    let _ = writeln!(ctx.out, "  • 真实充放电循环:   {cycle} 次");
    let _ = writeln!(ctx.out, "  • 出厂设计容量:     {design} mAh");
    let _ = writeln!(
        ctx.out,
        "  • 当前实际物理容量: {raw_max} mAh (相对出厂: {health_pct})"
    );
    let _ = writeln!(ctx.out, "  • 当前剩余电量:     {cur_cap}%");
    let _ = writeln!(ctx.out, "  • 当前电芯电压:     {:.3} V", voltage / 1000.0);
    if temp_str != "未知" {
        let _ = writeln!(ctx.out, "  • 电芯温度:         {temp_str}");
    }
    let _ = writeln!(
        ctx.out,
        "  • 充电状态:         {}",
        if is_charging { "⚡ 正在充电" } else { "🔋 放电中" }
    );
    if is_charging {
        let _ = writeln!(
            ctx.out,
            "  • 充电适配器:       {desc} ({watts}W | {volt:.1}V / {amp:.1}A)"
        );
    }
    let _ = writeln!(ctx.out, "{}", "=".repeat(58));
    Ok(0)
}

async fn cmd_perf(ctx: &mut Ctx, _args: &[String]) -> Result<i32> {
    let _ = writeln!(
        ctx.out,
        "⚡ 正在通过 CoreDevice RSD 与系统遥测获取真机实时性能大盘..."
    );
    let sess = ctx.connect(None).await?;
    let meta = get_device_metadata(&sess.rsd).await;
    // 本地宿主遥测：apple-device info（可用则用，不可用给出告警）
    let mut ram_total = 0.0f64;
    let mut thermal = "未知".to_string();
    let mut storage: Option<(f64, Option<f64>, Option<f64>)> = None;
    let mut uptime_sec = 0.0f64;
    let mut telemetry_err: Option<String> = None;
    match std::process::Command::new("apple-device").arg("info").output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(d) = v.get("data").and_then(|x| x.as_object()) {
                    ram_total = d.get("physical_memory_gb").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    thermal = d
                        .get("thermal_state")
                        .and_then(|x| x.as_str())
                        .unwrap_or("未知")
                        .to_string();
                    uptime_sec = d.get("uptime_seconds").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    if let Some(st) = d.get("storage").and_then(|x| x.as_object()) {
                        if let Some(total) = st.get("total_gb").and_then(|x| x.as_f64()) {
                            let free = st.get("free_gb").and_then(|x| x.as_f64());
                            let used = st.get("usage_percent").and_then(|x| x.as_f64());
                            storage = Some((total, free, used));
                        }
                    }
                }
            }
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            telemetry_err = Some(if err.is_empty() { "non-zero exit".into() } else { err.chars().take(80).collect() });
        }
        Err(e) => telemetry_err = Some(e.to_string().chars().take(80).collect()),
    }
    let uptime_str = if uptime_sec > 0.0 {
        format!(
            "{:.0} 小时 {:.0} 分钟",
            (uptime_sec / 3600.0).floor(),
            ((uptime_sec % 3600.0) / 60.0).floor()
        )
    } else {
        "未知".into()
    };
    let thermal_desc = match thermal.to_lowercase().as_str() {
        "nominal" => "🟢 正常 (Nominal - 性能满血)".to_string(),
        "fair" => "🟡 轻微温热 (Fair - 微降频)".to_string(),
        "serious" => "🟠 发热严峻 (Serious - 明显温控调度)".to_string(),
        "critical" => "🔴 极度过热 (Critical - 紧急节流降频)".to_string(),
        _ => thermal.clone(),
    };
    let _ = writeln!(ctx.out, "\n{}", "=".repeat(58));
    let _ = writeln!(ctx.out, "           📊 iPhone 原生系统运行与性能大盘");
    let _ = writeln!(ctx.out, "{}", "=".repeat(58));
    let _ = writeln!(
        ctx.out,
        "  • 硬件设备:         {} ({} - {})",
        meta.name, meta.product_type, meta.region
    );
    let _ = writeln!(ctx.out, "  • 系统版本:         iOS {}", meta.version);
    let _ = writeln!(ctx.out, "  • 系统连续开机:     {uptime_str}");
    let _ = writeln!(ctx.out, "  • 发热状态 (温控):  {thermal_desc}");
    if ram_total > 0.0 {
        let _ = writeln!(ctx.out, "  • 统一物理内存:     {ram_total:.2} GB RAM");
    }
    if let Some((total, free, used)) = storage {
        let tail = match (free, used) {
            (Some(f), Some(u)) => format!(" (已用: {u:.1}%, 剩余: {f:.1} GB)"),
            _ => String::new(),
        };
        let _ = writeln!(ctx.out, "  • 本地总闪存存储:   {total:.1} GB{tail}");
    }
    let _ = writeln!(ctx.out, "{}", "=".repeat(58));
    if let Some(e) = telemetry_err {
        let _ = writeln!(
            ctx.out,
            "⚠️  宿主遥测不可用（{e}），内存/存储/温控数据缺失。"
        );
    }
    Ok(0)
}

async fn cmd_syslog(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &[], &["-f", "--filter", "-t", "--duration", "-n", "--limit"])
        .map_err(Error)?;
    let filter = p.get(&["-f", "--filter"]).map(|s| s.to_lowercase());
    let duration: f64 = p
        .get(&["-t", "--duration"])
        .and_then(|s| s.parse().ok())
        .unwrap_or(10.0);
    let limit: i64 = p.get(&["-n", "--limit"]).and_then(|s| s.parse().ok()).unwrap_or(100);
    let _ = writeln!(
        ctx.out,
        "⚡ 正在通过 CoreDevice RSD 连接 iOS 内核控制台 (syslog)..."
    );
    if let Some(f) = &filter {
        let _ = writeln!(ctx.out, "🔍 关键字过滤: '{f}'");
    }
    let _ = writeln!(
        ctx.out,
        "⏱  持续监听: {duration:.0} 秒 (按 Ctrl+C 可提前中断)\n{}",
        "-".repeat(60)
    );
    let sess = ctx.connect(None).await?;
    let mut svc = sess.rsd.start_lockdown_service(ls::SYSLOG_RSD_SERVICE).await?;
    let start = Instant::now();
    let mut count = 0i64;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    'outer: while start.elapsed().as_secs_f64() < duration {
        let remaining = duration - start.elapsed().as_secs_f64();
        if remaining <= 0.0 {
            break;
        }
        let n = match tokio::time::timeout(
            Duration::from_secs_f64(remaining.min(1.0)),
            svc.read_some(&mut chunk),
        )
        .await
        {
            Ok(Ok(n)) => n,
            Ok(Err(_)) => break,
            Err(_) => continue,
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        while let Some(pos) = find_subslice(&buf, b"\n\x00") {
            let line: Vec<u8> = buf.drain(..pos + 2).collect();
            let raw = &line[..pos];
            let decoded = ls::decode_vis(raw);
            let text = String::from_utf8_lossy(&decoded).to_string();
            if count >= limit {
                break 'outer;
            }
            if start.elapsed().as_secs_f64() >= duration {
                break 'outer;
            }
            if let Some(f) = &filter {
                if !text.to_lowercase().contains(f) {
                    continue;
                }
            }
            let _ = writeln!(ctx.out, "{text}");
            let _ = ctx.out.flush();
            count += 1;
        }
    }
    let _ = writeln!(ctx.out, "{}", "-".repeat(60));
    let _ = writeln!(ctx.out, "✨ 监听结束，共捕获 {count} 条日志。");
    Ok(0)
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

#[allow(dead_code)]
fn _unused(d: &plist::Dictionary) -> String {
    let _ = pdata(d, "x");
    let _ = pint(d, "x");
    let _ = pstr(d, "x");
    serde_json::to_string(&plist_to_json(&plist::Value::Dictionary(d.clone()))).unwrap_or_default()
}