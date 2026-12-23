//! CLI 公共设施：上下文、参数解析、守护进程输出与确认闸门。

pub mod crash;
pub mod ctrl;
pub mod daemon;
pub mod diag;
pub mod doctor;
pub mod fs;
pub mod inspect;
pub mod install;
pub mod proc;
pub mod profile;
pub mod springboard;

use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

use crate::error::Result;
use crate::rsd::Session;

pub struct Ctx {
    pub out: Box<dyn Write + Send>,
    pub err: Box<dyn Write + Send>,
    /// 守护进程模式下由 daemon 注入的共享会话槽；本地运行为 None。
    pub session_slot: Option<Arc<AsyncMutex<Option<Arc<Session>>>>>,
}

impl Ctx {
    pub fn local() -> Ctx {
        Ctx {
            out: Box::new(std::io::stdout()),
            err: Box::new(std::io::stderr()),
            session_slot: None,
        }
    }

    pub async fn connect(&mut self, pairing: Option<&str>) -> Result<Arc<Session>> {
        if let Some(slot) = &self.session_slot {
            let mut g = slot.lock().await;
            if let Some(s) = g.as_ref() {
                return Ok(s.clone());
            }
            let s = Arc::new(Session::connect(pairing).await?);
            *g = Some(s.clone());
            return Ok(s);
        }
        Ok(Arc::new(Session::connect(pairing).await?))
    }
}

/// 轻量参数解析：支持布尔开关、带值选项、`--opt=value`、`--` 与位置参数。
pub struct ArgParser {
    pub pos: Vec<String>,
    opts: HashMap<String, Vec<String>>,
}

impl ArgParser {
    pub fn parse(
        args: &[String],
        bool_flags: &[&str],
        value_flags: &[&str],
    ) -> std::result::Result<Self, String> {
        let mut pos = Vec::new();
        let mut opts: HashMap<String, Vec<String>> = HashMap::new();
        let mut i = 0;
        while i < args.len() {
            let a = args[i].clone();
            if a == "--" {
                pos.extend(args[i + 1..].iter().cloned());
                break;
            }
            if a.starts_with('-') && a.len() > 1 && a.parse::<f64>().is_err() {
                if let Some((name, val)) = a.split_once('=') {
                    if value_flags.contains(&name) || bool_flags.contains(&name) {
                        opts.entry(name.to_string()).or_default().push(val.to_string());
                        i += 1;
                        continue;
                    }
                    return Err(format!("未知参数: {a}"));
                }
                if bool_flags.contains(&a.as_str()) {
                    opts.entry(a).or_default().push(String::new());
                } else if value_flags.contains(&a.as_str()) {
                    if i + 1 >= args.len() {
                        return Err(format!("参数 {a} 缺少取值"));
                    }
                    i += 1;
                    opts.entry(a).or_default().push(args[i].clone());
                } else {
                    return Err(format!("未知参数: {a}"));
                }
            } else {
                pos.push(a);
            }
            i += 1;
        }
        Ok(ArgParser { pos, opts })
    }

    pub fn has(&self, names: &[&str]) -> bool {
        names.iter().any(|n| self.opts.contains_key(*n))
    }

    pub fn get(&self, names: &[&str]) -> Option<String> {
        for n in names {
            if let Some(v) = self.opts.get(*n) {
                if let Some(last) = v.last() {
                    if !last.is_empty() {
                        return Some(last.clone());
                    }
                }
            }
        }
        None
    }

    pub fn count(&self, names: &[&str]) -> usize {
        names.iter().filter_map(|n| self.opts.get(*n)).map(|v| v.len()).sum()
    }
}

pub fn has_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

/// 不可逆操作闸门：未设置 CDTK_CONFIRM=yes 时以退出码 9 阻断。
pub fn guard(tool: &str, argv: &[String]) -> i32 {
    let dangerous = match tool {
        "install" => !argv.is_empty() && argv[0] == "uninstall",
        "fs" => argv.len() >= 2 && argv[1] == "rm",
        "springboard" => !argv.is_empty() && argv[0] == "apply",
        "proc" => {
            argv.len() >= 3 && argv[0] == "signal" && {
                let sig = argv[2].trim_start_matches('-').to_lowercase();
                matches!(sig.as_str(), "kill" | "term" | "9" | "15" | "sigkill" | "sigterm")
            }
        }
        _ => false,
    };
    if !dangerous {
        return 0;
    }
    let confirm = std::env::var("CDTK_CONFIRM").unwrap_or_default();
    if confirm.trim().eq_ignore_ascii_case("yes") {
        return 0;
    }
    let what = describe_danger(tool, argv);
    eprintln!(
        "\n🛑 Blocked (not confirmed):\n   action: {what}\n   This is irreversible. Get a human's approval first, then rerun\n   with:  CDTK_CONFIRM=yes {what}\n"
    );
    9
}

fn describe_danger(tool: &str, argv: &[String]) -> String {
    let script = format!("cdtk-{tool}");
    if tool == "proc" && argv.first().map(|s| s.as_str()) == Some("signal") && argv.len() > 2 {
        return format!("cdtk-proc signal {} {}", argv[2], argv[1]);
    }
    if tool == "fs" && argv.first().map(|s| s.as_str()) == Some("rm") && argv.len() > 1 {
        // fs app rm <bid> <path> / fs media rm <path>
        return format!("cdtk-fs {} rm {}", argv[0], argv[2..std::cmp::min(4, argv.len())].join(" "))
            .trim()
            .to_string();
    }
    let head: Vec<&str> = argv.iter().take(4).map(|s| s.as_str()).collect();
    format!("{script} {}", head.join(" ")).trim().to_string()
}

/// 若守护进程在运行则把命令交给它执行（流式输出并返回其退出码）。
/// 返回 None 表示应本地执行。
pub fn proxy_if_running(tool: &str, args: &[String]) -> Option<i32> {
    if std::env::var("CDTK_INSIDE_DAEMON").as_deref() == Ok("1") {
        return None;
    }
    if std::env::var("CDTK_NO_DAEMON").as_deref() == Ok("1") {
        return None;
    }
    let dir = std::env::var("CDTK_DAEMON_DIR").unwrap_or_else(|_| "/tmp/cdtk-daemon".into());
    let sock = std::path::Path::new(&dir).join("daemon.sock");
    let pinging = ping_daemon(&sock, 0.3);
    if tool == "doctor" {
        if let Some(info) = pinging {
            let has_session = info.get("session").and_then(|v| v.as_bool()).unwrap_or(false);
            let running = info.get("pong").and_then(|v| v.as_bool()).unwrap_or(false);
            if running && has_session {
                eprintln!(
                    "cdtk-daemon 正在运行并持有设备隧道；cdtk-doctor 会另开一条 RSD 会话把它顶掉。\n请先 `cdtk-daemon stop` 再跑体检。"
                );
                return Some(2);
            }
        }
        return None;
    }
    let mut stream = match std::os::unix::net::UnixStream::connect(&sock) {
        Ok(_) => None,
        Err(_) => {
            if std::env::var("CDTK_DAEMON_AUTOSTART").as_deref() == Ok("0")
                || std::env::var("CDTK_INSIDE_DAEMON").as_deref() == Ok("1")
            {
                None
            } else {
                start_daemon_process(&sock)
            }
        }
    };
    if stream.is_none() {
        stream = std::os::unix::net::UnixStream::connect(&sock).ok();
    }
    let Some(stream) = stream else { return None };
    let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let req = serde_json::json!({"tool": format!("cdtk-{tool}"), "argv": args, "cwd": cwd});
    use std::io::{BufRead, BufReader};
    let mut writer = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return None,
    };
    if writeln!(writer, "{}", req).is_err() {
        return None;
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                eprintln!("cdtk-daemon 中途断开（可能被系统回收内存）。可重试，或 CDTK_NO_DAEMON=1 走本地执行。");
                return Some(1);
            }
            Ok(_) => {
                let v: serde_json::Value = match serde_json::from_str(line.trim()) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if v.get("done").and_then(|d| d.as_bool()) == Some(true) {
                    return Some(v.get("rc").and_then(|r| r.as_i64()).unwrap_or(0) as i32);
                }
                if let Some(o) = v.get("out").and_then(|x| x.as_str()) {
                    let _ = std::io::stdout().write_all(o.as_bytes());
                    let _ = std::io::stdout().flush();
                }
                if let Some(e) = v.get("err").and_then(|x| x.as_str()) {
                    let _ = std::io::stderr().write_all(e.as_bytes());
                    let _ = std::io::stderr().flush();
                }
            }
            Err(_) => return Some(1),
        }
    }
}

pub fn ping_daemon(sock: &std::path::Path, timeout_secs: f32) -> Option<serde_json::Value> {
    use std::io::{BufRead, BufReader};
    let stream = std::os::unix::net::UnixStream::connect(sock).ok()?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs_f32(timeout_secs)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs_f32(timeout_secs)));
    let mut w = stream.try_clone().ok()?;
    w.write_all(b"{\"cmd\":\"ping\"}\n").ok()?;
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    serde_json::from_str(line.trim()).ok()
}

/// 自动拉起守护进程（cdtk daemon serve），等待 socket 就绪。
pub fn start_daemon_process(sock: &std::path::Path) -> Option<std::os::unix::net::UnixStream> {
    let dir = sock.parent()?;
    let _ = std::fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let exe = std::env::current_exe().ok()?;
    let log_path = dir.join("daemon.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok()?;
    let log2 = log.try_clone().ok()?;
    use std::process::{Command, Stdio};
    Command::new(exe)
        .arg("daemon")
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .env("CDTK_DAEMON_CHILD", "1")
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if let Ok(s) = std::os::unix::net::UnixStream::connect(sock) {
            return Some(s);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}

/// 从 plist 字典中取字符串列表。
pub fn plist_str_list(v: Option<&plist::Value>) -> Vec<String> {
    match v {
        Some(plist::Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_string().map(|s| s.to_string()))
            .collect(),
        Some(plist::Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

/// 工具总入口：按名字分发。
pub async fn dispatch(ctx: &mut Ctx, tool: &str, args: &[String]) -> i32 {
    let r = match tool {
        "ctrl" => ctrl::run(ctx, args).await,
        "install" => install::run(ctx, args).await,
        "fs" => fs::run(ctx, args).await,
        "profile" => profile::run(ctx, args).await,
        "springboard" => springboard::run(ctx, args).await,
        "crash" => crash::run(ctx, args).await,
        "diag" => diag::run(ctx, args).await,
        "inspect" => inspect::run(ctx, args).await,
        "proc" => proc::run(ctx, args).await,
        "doctor" => doctor::run(ctx, args).await,
        "daemon" => daemon::run(ctx, args).await,
        _ => Err(crate::error::Error(format!("未知工具: cdtk-{tool}"))),
    };
    match r {
        Ok(rc) => rc,
        Err(e) => {
            let _ = writeln!(ctx.err, "❌ {e}");
            1
        }
    }
}