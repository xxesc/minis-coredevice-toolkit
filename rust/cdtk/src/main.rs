use std::io::Write;
use std::process::exit;

use cdtk::tools::{self, Ctx};

const TOOLS: &[&str] = &[
    "install",
    "ctrl",
    "profile",
    "fs",
    "diag",
    "crash",
    "inspect",
    "springboard",
    "proc",
    "doctor",
    "daemon",
];

fn general_help() -> String {
    format!(
        "CDTK — CoreDevice ToolKit (Rust rewrite, v{})
运行在手机本地的低内存 CoreDevice / RSD 工具集。

用法:
  cdtk <工具> [参数...]
  cdtk-<工具> [参数...]          （busybox 风格符号链接，等价）

工具:
  install      枚举/安装/卸载应用（AFC + installation_proxy，本地重签名）
  ctrl         设备控制：启动 App、进程列表、HID 触控/滑动、手势
  profile      描述文件：静默列出/安装/移除 configuration profile
  fs           文件系统：App 沙盒 / Media 的 ls/cat/pull/push/put/mkdir/rm
  diag         诊断：电池/硬件信息、性能、系统日志（syslog）
  crash        崩溃报告：列出/查看/导出 .ips 崩溃日志
  inspect      WebInspector：枚举 H5 页面、eval / dump / nav
  springboard  SpringBoard 主屏布局备份/应用/恢复
  proc         DVT ProcessControl：内存限制豁免、发送信号
  doctor       环境与连通性体检（双语）
  daemon       常驻守护进程（复用设备隧道）

全局环境变量:
  CDTK_PAIRING_FILE   配对文件路径
  CDTK_RSD_HOST       RSD 主机（默认 10.7.0.1）
  CDTK_RSD_PORT       RSD 控制端口（默认 49152，支持自动端口漂移扫描）
  CDTK_NO_DAEMON=1    不使用/不自动拉起守护进程
  CDTK_CONFIRM=yes    放行不可逆高危操作（install uninstall / fs rm / springboard apply / proc signal kill|term）

用 `cdtk <工具> --help` 查看各工具用法。
",
        env!("CARGO_PKG_VERSION")
    )
}

fn print_tool_help(tool: &str) -> i32 {
    // 直接本地同步输出，不启动运行时，也不拉起守护进程。
    let mut ctx = Ctx::local();
    let args = vec!["--help".to_string()];
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("cdtk: 初始化运行时失败: {e}");
            return 1;
        }
    };
    rt.block_on(async { tools::dispatch(&mut ctx, tool, &args).await })
}

fn main() {
    let raw_args: Vec<String> = std::env::args().collect();
    let argv0 = raw_args.first().cloned().unwrap_or_else(|| "cdtk".into());
    let base = std::path::Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("cdtk")
        .to_string();

    let (tool, args): (String, Vec<String>) = if let Some(t) = base.strip_prefix("cdtk-") {
        (t.to_string(), raw_args[1..].to_vec())
    } else {
        if raw_args.len() <= 1 {
            let _ = write!(std::io::stdout(), "{}", general_help());
            exit(0);
        }
        let first = raw_args[1].clone();
        if first == "-h" || first == "--help" || first == "help" {
            let _ = write!(std::io::stdout(), "{}", general_help());
            exit(0);
        }
        if first == "-V" || first == "--version" {
            let _ = writeln!(std::io::stdout(), "cdtk {}", env!("CARGO_PKG_VERSION"));
            exit(0);
        }
        if !TOOLS.contains(&first.as_str()) {
            if first.starts_with("cdtk-") {
                let t = first.trim_start_matches("cdtk-").to_string();
                if TOOLS.contains(&t.as_str()) {
                    (t, raw_args[2..].to_vec())
                } else {
                    eprintln!("cdtk: 未知工具 {first}\n");
                    let _ = write!(std::io::stderr(), "{}", general_help());
                    exit(127);
                }
            } else {
                eprintln!("cdtk: 未知工具 {first}\n");
                let _ = write!(std::io::stderr(), "{}", general_help());
                exit(127);
            }
        } else {
            (first, raw_args[2..].to_vec())
        }
    };

    if !TOOLS.contains(&tool.as_str()) {
        eprintln!("cdtk: 未知工具 cdtk-{tool}\n");
        let _ = write!(std::io::stderr(), "{}", general_help());
        exit(127);
    }

    // -h/--help 永远本地解析，不启动守护进程。
    if tools::has_help(&args) {
        exit(print_tool_help(&tool));
    }

    // 不可逆操作闸门（CDTK_CONFIRM=yes 放行；否则退出码 9）。
    let grc = tools::guard(&tool, &args);
    if grc != 0 {
        exit(grc);
    }

    // daemon 自身与 doctor 不在守护进程里代理执行；其余工具若守护进程在跑则交给它。
    if tool != "daemon" && tool != "doctor" {
        if let Some(rc) = tools::proxy_if_running(&tool, &args) {
            exit(rc);
        }
    } else if tool == "doctor" {
        if let Some(rc) = tools::proxy_if_running(&tool, &args) {
            exit(rc);
        }
    }

    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("cdtk: 初始化运行时失败: {e}");
            exit(1);
        }
    };
    let rc = rt.block_on(async {
        let mut ctx = Ctx::local();
        tools::dispatch(&mut ctx, &tool, &args).await
    });
    exit(rc);
}
