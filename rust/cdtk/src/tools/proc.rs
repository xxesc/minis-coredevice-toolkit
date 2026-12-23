//! cdtk-proc: 基于 DVT Instruments (dtservicehub) 的进程特权与内存限制豁免。

use std::io::Write;
use std::time::Instant;

use serde_json::Value as Json;

use super::{has_help, ArgParser, Ctx};
use crate::dtx::{json_as_bool, json_as_i64, Arg, DtxConnection};
use crate::error::{Error, Result};

const HELP: &str = "用法: cdtk-proc <命令> [参数]

iOS 原生进程特权与内存限制豁免中枢 (CoreDevice RSD + DVT ProcessControl)

命令:
  mem <target>                       一键豁免目标应用的 Jetsam 内存上限，彻底防杀后台
                                     target: 应用 Bundle ID（如 com.example.app）或目标 PID
  signal <target> <signal> [-y]      向目标进程注入底层系统信号（stop / cont / kill / term 或 1-64）
                                     高危操作必须显式追加 -y / --yes
";

const PROC_CHANNEL: i32 = 1;
const PROC_IDENTIFIER: &str = "com.apple.instruments.server.services.processcontrol";

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if args.is_empty() {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(1);
    }
    if has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(0);
    }
    match args[0].as_str() {
        "mem" => cmd_mem(ctx, &args[1..]).await,
        "signal" => cmd_signal(ctx, &args[1..]).await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

async fn open_process_control(ctx: &mut Ctx) -> Result<DtxConnection> {
    let sess = ctx.connect(None).await?;
    let mut dtx = DtxConnection::connect_rsd(&sess.rsd).await?;
    dtx.request_channel(PROC_CHANNEL, PROC_IDENTIFIER).await?;
    Ok(dtx)
}

async fn resolve_pid(dtx: &mut DtxConnection, target: &str) -> Result<Option<i64>> {
    if target.chars().all(|c| c.is_ascii_digit()) && !target.is_empty() {
        if let Ok(pid) = target.parse::<i64>() {
            return Ok(Some(pid));
        }
    }
    let reply = dtx
        .invoke(
            PROC_CHANNEL,
            "processIdentifierForBundleIdentifier:",
            &[Arg::Archived(Json::String(target.to_string()))],
        )
        .await?;
    if let Some(v) = reply {
        if let Some(pid) = json_as_i64(&v) {
            if pid > 0 {
                return Ok(Some(pid));
            }
        }
    }
    Ok(None)
}

async fn cmd_mem(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &[], &[]).map_err(Error)?;
    let Some(target) = p.pos.first().cloned() else {
        let _ = writeln!(ctx.err, "用法: cdtk-proc mem <target>");
        return Ok(2);
    };
    let _ = writeln!(
        ctx.out,
        "⚡ 正在连接 DVT Instruments 服务，准备豁免目标进程内存限制: \x1b[1;36m{target}\x1b[0m..."
    );
    let t0 = Instant::now();
    let mut dtx = open_process_control(ctx).await?;
    let Some(pid) = resolve_pid(&mut dtx, &target).await? else {
        let _ = writeln!(
            ctx.out,
            "❌ 未找到运行中的进程: {target}！请确保目标应用已启动。"
        );
        return Ok(1);
    };
    let _ = writeln!(ctx.out, "🎯 命中目标进程 PID: \x1b[1;32m{pid}\x1b[0m");
    let _ = writeln!(ctx.out, "🛡️  正在向 iOS 内核申请豁免 Jetsam 内存查杀限制...");
    let reply = dtx
        .invoke(
            PROC_CHANNEL,
            "requestDisableMemoryLimitsForPid:",
            &[Arg::Int32(pid as i32)],
        )
        .await?;
    let ok = reply.as_ref().and_then(json_as_bool).unwrap_or(false);
    if !ok {
        let _ = writeln!(
            ctx.out,
            "\n❌ 设备拒绝了内存限制豁免请求 (DisableMemoryLimitError): {reply:?}"
        );
        return Ok(1);
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let _ = writeln!(ctx.out, "\n{}", "═".repeat(68));
    let _ = writeln!(ctx.out, " ✅ 豁免请求已提交 (disable_memory_limit_for_pid 返回正常)");
    let _ = writeln!(ctx.out, "{}", "═".repeat(68));
    let _ = writeln!(ctx.out, "  • 目标标识:   {target}");
    let _ = writeln!(ctx.out, "  • 进程 PID:   {pid}");
    let _ = writeln!(ctx.out, "  • 操作耗时:   {elapsed:.2} 秒");
    let _ = writeln!(ctx.out, "{}", "═".repeat(68));
    let _ = writeln!(
        ctx.out,
        "⚠️  说明: 这只是一次 RPC 调用成功，工具无法校验内核是否真的放宽了上限；"
    );
    let _ = writeln!(
        ctx.out,
        "   豁免也只对本次进程运行有效，App 重启后失效，需重新执行。\n"
    );
    Ok(0)
}

fn parse_signal(token: &str) -> Option<(String, i32)> {
    let t = token.trim().to_lowercase();
    let named = match t.as_str() {
        "stop" => Some(17),
        "cont" => Some(19),
        "kill" => Some(9),
        "term" => Some(15),
        _ => None,
    };
    if let Some(v) = named {
        return Some((t, v));
    }
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(v) = t.parse::<i32>() {
            if (1..=64).contains(&v) {
                return Some((v.to_string(), v));
            }
        }
    }
    None
}

fn json_display(v: &Json) -> String {
    match v {
        Json::Null => "None".into(),
        Json::Bool(b) => (if *b { "True" } else { "False" }).into(),
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

async fn cmd_signal(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let p = ArgParser::parse(args, &["-y", "--yes"], &[]).map_err(Error)?;
    if p.pos.len() < 2 {
        let _ = writeln!(ctx.err, "用法: cdtk-proc signal <target> <signal> [-y]");
        return Ok(2);
    }
    let mut target = p.pos[0].clone();
    let mut signal = p.pos[1].clone();
    let name_t = parse_signal(&target);
    let name_s = parse_signal(&signal);
    if name_t.is_some() && name_s.is_none() {
        std::mem::swap(&mut target, &mut signal);
        let _ = writeln!(
            ctx.out,
            "ℹ️  检测到参数顺序写反，已按 target={target} signal={signal} 执行"
        );
    }
    let Some((sig_name, sig_val)) = parse_signal(&signal) else {
        let _ = writeln!(ctx.out, "❌ 无法识别的信号: {signal}");
        let _ = writeln!(
            ctx.out,
            "   可用: stop (SIGSTOP) / cont (SIGCONT) / kill (SIGKILL) / term (SIGTERM)，或 1-64 的数字"
        );
        return Ok(2);
    };
    if !p.has(&["-y", "--yes"]) {
        let _ = writeln!(
            ctx.out,
            "🛑 [安全阻断] 准备向进程 {target} 发送信号: {signal}"
        );
        let _ = writeln!(ctx.out, "   警告：SIGKILL/SIGSTOP 可能直接终止或冻结系统进程。");
        let _ = writeln!(ctx.out, "   此高危操作必须显式追加 -y / --yes 参数方可执行。");
        return Ok(1);
    }
    let _ = writeln!(
        ctx.out,
        "⚡ 正在向进程 \x1b[1;36m{target}\x1b[0m 注入内核信号: \x1b[33m{sig_name} (SIG={sig_val})\x1b[0m..."
    );
    let mut dtx = open_process_control(ctx).await?;
    let Some(pid) = resolve_pid(&mut dtx, &target).await? else {
        let _ = writeln!(ctx.out, "❌ 未找到运行中的目标进程: {target}！");
        return Ok(1);
    };
    let reply = dtx
        .invoke(
            PROC_CHANNEL,
            "sendSignal:toPid:",
            &[
                Arg::Archived(Json::Number(sig_val.into())),
                Arg::Archived(Json::Number(pid.into())),
            ],
        )
        .await?;
    let shown = match &reply {
        Some(v) => json_display(v),
        None => "None".into(),
    };
    let _ = writeln!(ctx.out, "✅ 信号已成功发送至 PID {pid}！返回: {shown}");
    Ok(0)
}