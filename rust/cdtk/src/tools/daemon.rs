//! cdtk-daemon: 常驻守护进程，持有 RSD 隧道并复用给后续 cdtk-* 命令。

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, Mutex as AsyncMutex, Notify};

use super::{ping_daemon, Ctx};
use crate::error::{Error, Result};
use crate::rsd::Session;

const HELP: &str = "用法: cdtk-daemon <命令>

  start     启动守护进程（后台）
  stop      停止守护进程（释放隧道）
  status    查看状态
  serve     前台运行（调试用）
";

fn daemon_dir() -> PathBuf {
    PathBuf::from(std::env::var("CDTK_DAEMON_DIR").unwrap_or_else(|_| "/tmp/cdtk-daemon".into()))
}

fn sock_path(dir: &Path) -> PathBuf {
    dir.join("daemon.sock")
}

fn log_line(msg: &str) {
    let dir = daemon_dir();
    let p = dir.join("daemon.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{msg}");
    }
}

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("status");
    match cmd {
        "-h" | "--help" => {
            let _ = write!(ctx.out, "{HELP}");
            Ok(0)
        }
        "start" => cmd_start(ctx),
        "stop" => cmd_stop(ctx),
        "status" => cmd_status(ctx),
        "serve" => serve().await,
        other => Err(Error(format!("未知子命令: {other}\n\n{HELP}"))),
    }
}

fn cmd_status(ctx: &mut Ctx) -> Result<i32> {
    let dir = daemon_dir();
    let sock = sock_path(&dir);
    match ping_daemon(&sock, 1.0) {
        Some(info) if info.get("pong").and_then(|v| v.as_bool()) == Some(true) => {
            let pid = info.get("pid").and_then(|v| v.as_i64()).unwrap_or(0);
            let uptime = info.get("uptime").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let commands = info.get("commands").and_then(|v| v.as_i64()).unwrap_or(0);
            let session = info.get("session").and_then(|v| v.as_bool()).unwrap_or(false);
            let idle = info.get("idle").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let _ = writeln!(
                ctx.out,
                "cdtk-daemon: 运行中 pid={pid} uptime={uptime:.0}s 命令数={commands} 隧道={} 空闲={idle:.0}s",
                if session { "已建立" } else { "未建立" }
            );
            Ok(0)
        }
        _ => {
            let _ = writeln!(ctx.out, "cdtk-daemon: 未运行");
            Ok(1)
        }
    }
}

fn cmd_start(ctx: &mut Ctx) -> Result<i32> {
    let dir = daemon_dir();
    let sock = sock_path(&dir);
    if let Some(info) = ping_daemon(&sock, 0.5) {
        if info.get("pong").and_then(|v| v.as_bool()) == Some(true) {
            let _ = writeln!(ctx.out, "cdtk-daemon: 已在运行");
            return Ok(0);
        }
    }
    std::fs::create_dir_all(&dir).map_err(|e| Error(format!("创建 {} 失败: {e}", dir.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let log_path = dir.join("daemon.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| Error(format!("打开 {} 失败: {e}", log_path.display())))?;
    let log2 = log
        .try_clone()
        .map_err(|e| Error(format!("复制日志句柄失败: {e}")))?;
    let exe = std::env::current_exe().map_err(|e| Error(format!("无法定位可执行文件: {e}")))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(log2))
        .env("CDTK_DAEMON_CHILD", "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    cmd.spawn().map_err(|e| Error(format!("启动守护进程失败: {e}")))?;
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Some(info) = ping_daemon(&sock, 0.3) {
            if info.get("pong").and_then(|v| v.as_bool()) == Some(true) {
                let _ = writeln!(ctx.out, "cdtk-daemon: 已启动");
                return Ok(0);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = writeln!(
        ctx.err,
        "cdtk-daemon: 启动失败，见 {}/daemon.log",
        dir.display()
    );
    Ok(1)
}

fn send_cmd(sock: &Path, req: &str, timeout: Duration) -> Option<Value> {
    use std::io::{BufRead, BufReader as StdBufReader};
    let stream = std::os::unix::net::UnixStream::connect(sock).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut w = stream.try_clone().ok()?;
    w.write_all(req.as_bytes()).ok()?;
    w.write_all(b"\n").ok()?;
    let mut r = StdBufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    serde_json::from_str(line.trim()).ok()
}

fn cmd_stop(ctx: &mut Ctx) -> Result<i32> {
    let dir = daemon_dir();
    let sock = sock_path(&dir);
    if send_cmd(&sock, "{\"cmd\":\"shutdown\"}", Duration::from_secs(2)).is_none() {
        let _ = writeln!(ctx.out, "cdtk-daemon: 未运行");
        return Ok(0);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if std::os::unix::net::UnixStream::connect(&sock).is_err() {
            let _ = writeln!(ctx.out, "cdtk-daemon: 已停止");
            return Ok(0);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = writeln!(ctx.err, "cdtk-daemon: 已发送停止请求（等待退出超时）");
    Ok(1)
}

// ───────────────────────── serve ─────────────────────────

enum Wire {
    Event(Value),
    Done(i32),
}

struct ChannelWriter {
    tx: mpsc::UnboundedSender<Wire>,
    key: &'static str,
    pending: Vec<u8>,
}

impl ChannelWriter {
    fn new(tx: mpsc::UnboundedSender<Wire>, key: &'static str) -> Self {
        ChannelWriter {
            tx,
            key,
            pending: Vec::new(),
        }
    }

    fn flush_valid_prefix(&mut self) {
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(s) => {
                    if !s.is_empty() {
                        let _ = self.tx.send(Wire::Event(json!({ self.key: s })));
                    }
                    self.pending.clear();
                    return;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid == 0 {
                        return;
                    }
                    let s = String::from_utf8_lossy(&self.pending[..valid]).into_owned();
                    let _ = self.tx.send(Wire::Event(json!({ self.key: s })));
                    self.pending.drain(..valid);
                }
            }
        }
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        self.flush_valid_prefix();
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Daemon {
    session_slot: Arc<AsyncMutex<Option<Arc<Session>>>>,
    exec_lock: Arc<AsyncMutex<()>>,
    last_used: Arc<std::sync::Mutex<Instant>>,
    started: Instant,
    commands: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    shutdown: Arc<Notify>,
}

async fn handle_ping(daemon: &Daemon, w: &mut tokio::net::unix::OwnedWriteHalf) {
    let (has_session, idle) = {
        let guard = daemon.session_slot.lock().await;
        let has = guard.is_some();
        let idle = daemon
            .last_used
            .lock()
            .map(|t| t.elapsed().as_secs_f64())
            .unwrap_or(0.0);
        (has, idle)
    };
    let info = json!({
        "pong": true,
        "pid": std::process::id(),
        "session": has_session,
        "uptime": (daemon.started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "commands": daemon.commands.load(Ordering::SeqCst),
        "idle": (idle * 10.0).round() / 10.0,
    });
    let _ = w.write_all(format!("{info}\n").as_bytes()).await;
    let _ = w.flush().await;
}

async fn handle_client(daemon: Arc<Daemon>, stream: UnixStream) {
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    let mut line = String::new();
    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let req: Value = match serde_json::from_str(line.trim()) {
        Ok(v) => v,
        Err(_) => {
            let _ = w.write_all(b"{\"err\":\"bad request\"}\n{\"done\":true,\"rc\":2}\n").await;
            let _ = w.flush().await;
            return;
        }
    };
    if let Some(cmd) = req.get("cmd").and_then(|v| v.as_str()) {
        match cmd {
            "ping" => {
                handle_ping(&daemon, &mut w).await;
                return;
            }
            "shutdown" => {
                let _ = w.write_all(b"{\"bye\":true}\n").await;
                let _ = w.flush().await;
                daemon.shutdown.notify_waiters();
                return;
            }
            _ => {
                let _ = w
                    .write_all(b"{\"err\":\"unknown cmd\"}\n{\"done\":true,\"rc\":2}\n")
                    .await;
                let _ = w.flush().await;
                return;
            }
        }
    }

    let _guard = daemon.exec_lock.lock().await;
    daemon.active.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut t) = daemon.last_used.lock() {
        *t = Instant::now();
    }
    let tool_full = req.get("tool").and_then(|v| v.as_str()).unwrap_or("");
    let tool = tool_full.strip_prefix("cdtk-").unwrap_or(tool_full).to_string();
    let argv: Vec<String> = req
        .get("argv")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(cwd) = req.get("cwd").and_then(|v| v.as_str()) {
        let _ = std::env::set_current_dir(cwd);
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<Wire>();
    let tx_done = tx.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(item) = rx.recv().await {
            match item {
                Wire::Event(v) => {
                    let s = format!("{v}\n");
                    if w.write_all(s.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = w.flush().await;
                }
                Wire::Done(rc) => {
                    let s = format!("{}\n", json!({"done": true, "rc": rc}));
                    let _ = w.write_all(s.as_bytes()).await;
                    let _ = w.flush().await;
                    break;
                }
            }
        }
    });

    let rc = if tool.is_empty() {
        let _ = tx.send(Wire::Event(json!({"err": "cdtk-daemon: 未知工具\n"})));
        127
    } else {
        let mut ctx = Ctx {
            out: Box::new(ChannelWriter::new(tx.clone(), "out")),
            err: Box::new(ChannelWriter::new(tx.clone(), "err")),
            session_slot: Some(daemon.session_slot.clone()),
        };
        let r = dispatch_child(&mut ctx, &tool, &argv).await;
        drop(ctx);
        r
    };
    let _ = tx_done.send(Wire::Done(rc));
    let _ = writer_task.await;

    if rc != 0 {
        // 失败后丢弃共享会话：可能是隧道已死（锁屏 / 代理断开 / 设备拒绝），下一条命令重新握手。
        let mut slot = daemon.session_slot.lock().await;
        let _ = slot.take();
    }
    daemon.commands.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut t) = daemon.last_used.lock() {
        *t = Instant::now();
    }
    daemon.active.fetch_sub(1, Ordering::SeqCst);
}

/// 守护进程内执行的工具分发（不含 daemon / doctor，避免递归引用 serve 的 future）。
async fn dispatch_child(ctx: &mut Ctx, tool: &str, args: &[String]) -> i32 {
    use super::{crash, ctrl, diag, fs, inspect, install, proc, profile, springboard};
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
        _ => Err(Error(format!("cdtk-daemon: 未知工具 {tool:?}"))),
    };
    match r {
        Ok(rc) => rc,
        Err(e) => {
            let _ = writeln!(ctx.err, "❌ {e}");
            1
        }
    }
}

pub async fn serve() -> Result<i32> {
    let dir = daemon_dir();
    std::fs::create_dir_all(&dir).map_err(|e| Error(format!("创建 {} 失败: {e}", dir.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    // 单实例锁
    let lock_path = dir.join("daemon.lock");
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| Error(format!("打开锁文件失败: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            log_line("another daemon is already running, exiting");
            return Ok(0);
        }
    }
    let sock = sock_path(&dir);
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).map_err(|e| Error(format!("绑定 {} 失败: {e}", sock.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::write(dir.join("daemon.pid"), std::process::id().to_string()).ok();
    std::env::set_var("CDTK_INSIDE_DAEMON", "1");

    let idle_secs: f64 = std::env::var("CDTK_DAEMON_IDLE")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(300.0);

    let daemon = Arc::new(Daemon {
        session_slot: Arc::new(AsyncMutex::new(None)),
        exec_lock: Arc::new(AsyncMutex::new(())),
        last_used: Arc::new(std::sync::Mutex::new(Instant::now())),
        started: Instant::now(),
        commands: Arc::new(AtomicUsize::new(0)),
        active: Arc::new(AtomicUsize::new(0)),
        shutdown: Arc::new(Notify::new()),
    });

    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let stopping = Arc::new(AtomicBool::new(false));
    loop {
        tokio::select! {
            res = listener.accept() => {
                match res {
                    Ok((stream, _)) => {
                        let d = daemon.clone();
                        tokio::spawn(async move { handle_client(d, stream).await; });
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
            _ = daemon.shutdown.notified() => {
                stopping.store(true, Ordering::SeqCst);
                break;
            }
            _ = tick.tick() => {
                let idle = daemon.last_used.lock().map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
                let active = daemon.active.load(Ordering::SeqCst);
                if active == 0 && idle > idle_secs {
                    break;
                }
            }
        }
    }
    // 清理：释放会话与 socket/pid
    {
        let mut slot = daemon.session_slot.lock().await;
        let _ = slot.take();
    }
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_file(dir.join("daemon.pid"));
    let _ = &stopping;
    Ok(0)
}