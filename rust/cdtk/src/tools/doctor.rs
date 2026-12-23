//! cdtk-doctor: CoreDevice RSD 环境与连通性体检（双语）。

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use super::{has_help, Ctx};
use crate::error::Result;
use crate::lock::SessionLock;
use crate::pairing::{self, PairingRecord, VerifyResult};
use crate::rsd;

const HELP: &str = "cdtk-doctor — CoreDevice RSD 环境体检

用法: cdtk-doctor [选项]
  （无选项）        跑完整体检（含真实握手并建一次隧道）
  --zh / --cn       中文输出（默认按 LANG 自动判断）
  --show-udid       显示完整配对标识（默认打码）
  --no-sweep        不清理 /tmp 下残留的 cdtk_* 会话目录
  -h, --help        显示本帮助（不会连接设备）

注意：体检会发起真实握手（与正在运行的 cdtk 会话同锁排队），
      装包/拷沙盒等长任务进行中不要跑。
";

const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

struct Doctor {
    is_zh: bool,
    show_udid: bool,
    host: String,
    port: u16,
    tried_ports: Vec<u16>,
    errors: Vec<(String, String)>,
    warnings: Vec<(String, String)>,
    tunnel_conn: Option<(tokio::net::TcpStream, VerifyResult)>,
}

impl Doctor {
    fn new(is_zh: bool, show_udid: bool) -> Doctor {
        let host = std::env::var("CDTK_RSD_HOST").unwrap_or_else(|_| "10.7.0.1".into());
        let port = std::env::var("CDTK_RSD_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(49152);
        Doctor {
            is_zh,
            show_udid,
            host,
            port,
            tried_ports: Vec::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
            tunnel_conn: None,
        }
    }

    fn pass(&self) -> String {
        if self.is_zh {
            format!("{GREEN}✅ [通过]{RESET}")
        } else {
            format!("{GREEN}✅ [PASS]{RESET}")
        }
    }
    fn fail(&self) -> String {
        if self.is_zh {
            format!("{RED}❌ [失败]{RESET}")
        } else {
            format!("{RED}❌ [FAIL]{RESET}")
        }
    }
    fn warn(&self) -> String {
        if self.is_zh {
            format!("{YELLOW}⚠️  [警告]{RESET}")
        } else {
            format!("{YELLOW}⚠️  [WARN]{RESET}")
        }
    }

    fn t(&self, zh: &'static str, en: &'static str) -> &'static str {
        if self.is_zh {
            zh
        } else {
            en
        }
    }
}

fn which(cmd: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(cmd);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn cleanup_stale_temp_dirs(max_age_s: u64) -> usize {
    let mut removed = 0usize;
    let Ok(rd) = std::fs::read_dir("/tmp") else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if !name.starts_with("cdtk_") {
            continue;
        }
        let path = ent.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let age = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if age <= max_age_s {
            continue;
        }
        let pid_file = path.join("pid");
        if !pid_file.exists() {
            continue; // 没有 pid = 可能正在启动，宁可留着
        }
        let mut alive = false;
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                if pid > 0 {
                    let rc = unsafe { libc::kill(pid, 0) };
                    if rc == 0 {
                        alive = true;
                    } else {
                        let err = std::io::Error::last_os_error();
                        if err.raw_os_error() == Some(libc::EPERM) {
                            alive = true;
                        }
                    }
                }
            }
        }
        if alive {
            continue;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub async fn run(ctx: &mut Ctx, args: &[String]) -> Result<i32> {
    if has_help(args) {
        let _ = write!(ctx.out, "{HELP}");
        return Ok(0);
    }
    let lang_env = ["LANG", "LC_ALL", "LANGUAGE"]
        .iter()
        .map(|k| std::env::var(k).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let is_zh = args.iter().any(|a| a == "--zh" || a == "--cn") || lang_env.contains("zh");
    let show_udid = args.iter().any(|a| a == "--show-udid");
    let no_sweep = args.iter().any(|a| a == "--no-sweep");

    let title = if is_zh {
        "🩺 CoreDevice RSD 极客工具链环境体检医生 (cdtk-doctor)"
    } else {
        "🩺 CoreDevice RSD Geek Toolkit Health Doctor (cdtk-doctor)"
    };
    let _ = writeln!(ctx.out, "\n{BOLD}{CYAN}{title}{RESET}");
    let _ = writeln!(ctx.out, "{}", "=".repeat(66));

    if !no_sweep {
        let swept = cleanup_stale_temp_dirs(86400);
        if swept > 0 {
            if is_zh {
                let _ = writeln!(ctx.out, "  🧹 已清理残留会话临时目录: {swept} in /tmp\n");
            } else {
                let _ = writeln!(ctx.out, "  🧹 Cleaned stale session dirs: {swept} in /tmp\n");
            }
        }
    }

    let mut doc = Doctor::new(is_zh, show_udid);
    let pass = doc.pass();

    // 1. 基础运行时
    {
        let sec = if is_zh {
            "1. 检查基础系统运行时与命令依赖:"
        } else {
            "1. Checking Base System Runtimes & Commands:"
        };
        let _ = writeln!(ctx.out, "\n{BOLD}{sec}{RESET}");
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "cdtk".into());
        let lbl = doc.t("Rust 主程序", "Rust Runtime");
        let _ = writeln!(
            ctx.out,
            "  {pass} {lbl}: {exe} (cdtk {})",
            env!("CARGO_PKG_VERSION")
        );
        let signer = which("zsign")
            .or_else(|| which("rcodesign"))
            .or_else(|| {
                let p = PathBuf::from("/usr/local/bin/rcodesign");
                if p.exists() {
                    Some(p)
                } else {
                    None
                }
            });
        if let Some(p) = signer {
            let lbl = doc.t("重签名后端", "Signing backend");
            let _ = writeln!(ctx.out, "  {pass} {lbl}: {}", p.display());
        } else {
            let msg = doc.t(
                "未检测到 zsign 或 rcodesign（可选，仅 cdtk-install 本地重签名需要）",
                "zsign/rcodesign not found (optional; only needed for cdtk-install local signing)",
            );
            let warn = doc.warn();
            let _ = writeln!(ctx.out, "  {warn} {msg}");
            doc.warnings.push((
                doc.t("未安装签名器", "zsign not installed").to_string(),
                doc.t(
                    "安装 zsign 或 rcodesign 静态包（cdtk-install 会自动选择可用后端）",
                    "Install zsign or rcodesign (cdtk-install auto-selects whichever is available)",
                )
                .to_string(),
            ));
        }
    }

    // 2. 核心协议栈
    {
        let sec = if is_zh {
            "2. 检查核心协议栈:"
        } else {
            "2. Checking Core Protocol Stack:"
        };
        let _ = writeln!(ctx.out, "\n{BOLD}{sec}{RESET}");
        let pass = doc.pass();
        let msg = doc.t(
            "Rust 原生协议栈内建: RPPairing / TLS 1.2 PSK / 用户态 TCP / RemoteXPC",
            "Rust-native protocol stack built in: RPPairing / TLS 1.2 PSK / userspace TCP / RemoteXPC",
        );
        let _ = writeln!(ctx.out, "  {pass} {msg}");
        let msg = doc.t(
            "单二进制 busybox 风格工具集，无需 Python / Node.js 运行时",
            "Single busybox-style binary; no Python / Node.js runtime required",
        );
        let _ = writeln!(ctx.out, "  {pass} {msg}");
    }

    // 3. 配对文件
    let mut record: Option<PairingRecord> = None;
    {
        let sec = if is_zh {
            "3. 检查设备配对凭据 (.plist):"
        } else {
            "3. Checking Device Pairing Credentials (.plist):"
        };
        let _ = writeln!(ctx.out, "\n{BOLD}{sec}{RESET}");
        let pass = doc.pass();
        let fail = doc.fail();
        let warn = doc.warn();
        match pairing::find_pairing_file() {
            Ok(Some(path)) => {
                let lbl = doc.t("发现配对文件", "Found pairing file");
                let _ = writeln!(ctx.out, "  {pass} {lbl}: {path}");
                let mode_before = std::fs::metadata(&path)
                    .map(|m| {
                        use std::os::unix::fs::PermissionsExt;
                        m.permissions().mode() & 0o777
                    })
                    .unwrap_or(0);
                if mode_before & 0o077 != 0 {
                    let msg = if is_zh {
                        format!("配对文件权限过宽 ({:o})，生产环境要求属主独占 0600", mode_before)
                    } else {
                        format!("Pairing file permissions too open ({:o}); requires 0600", mode_before)
                    };
                    let _ = writeln!(ctx.out, "  {warn} {msg}");
                    doc.warnings.push((
                        if is_zh {
                            format!("配对文件权限需收紧: {path}")
                        } else {
                            format!("Tighten pairing file permissions: {path}")
                        },
                        format!("chmod 600 '{path}'"),
                    ));
                } else {
                    let ok_perm = doc.t(
                        "配对文件安全权限合规 (0600 属主独占)",
                        "Pairing file security compliant (0600 owner exclusive)",
                    );
                    let _ = writeln!(ctx.out, "  {pass} {ok_perm}");
                }
                match pairing::load_pairing(Some(&path)) {
                    Ok(rec) => {
                        let lbl = doc.t("配对标识", "Pairing identifier");
                        let ident = rec.identifier.clone();
                        let (shown, hint) = if doc.show_udid {
                            (ident.clone(), String::new())
                        } else {
                            let s = if ident.chars().count() > 8 {
                                format!("{}…", ident.chars().take(8).collect::<String>())
                            } else {
                                "…".into()
                            };
                            (
                                s,
                                doc.t(
                                    "（已打码，--show-udid 可显示）",
                                    " (masked; --show-udid to reveal)",
                                )
                                .to_string(),
                            )
                        };
                        let _ = writeln!(ctx.out, "  {pass} {lbl}: {shown}{hint}");
                        record = Some(rec);
                    }
                    Err(e) => {
                        let msg = if is_zh {
                            format!("解析配对文件失败: {e}")
                        } else {
                            format!("Failed to parse pairing file: {e}")
                        };
                        let _ = writeln!(ctx.out, "  {fail} {msg}");
                        doc.errors.push((
                            doc.t("配对文件损坏或无法读取", "Corrupted or unreadable pairing file")
                                .to_string(),
                            if is_zh {
                                format!("请核对文件格式: {e}")
                            } else {
                                format!("Verify pairing record: {e}")
                            },
                        ));
                    }
                }
            }
            Ok(None) => {
                let msg = doc.t(
                    "未检测到任何设备配对记录文件 (*.plist)",
                    "No device pairing (.plist) file found",
                );
                let _ = writeln!(ctx.out, "  {fail} {msg}");
                doc.errors.push((
                    doc.t("未找到配对凭据", "No device pairing file found").to_string(),
                    doc.t(
                        "请将配对文件放入 /root/.cdtk/pairing/ 并执行 chmod 600",
                        "Place your pairing record in /root/.cdtk/pairing/ and run chmod 600",
                    )
                    .to_string(),
                ));
            }
            Err(e) => {
                let msg = if is_zh {
                    format!("解析配对文件失败: {e}")
                } else {
                    format!("Failed to parse pairing file: {e}")
                };
                let _ = writeln!(ctx.out, "  {fail} {msg}");
                doc.errors.push((
                    doc.t("配对文件损坏或无法读取", "Corrupted or unreadable pairing file")
                        .to_string(),
                    format!("{e}"),
                ));
            }
        }
    }

    // 4/5/6 全程持会话锁
    let lock = match SessionLock::acquire().await {
        Ok(l) => Some(l),
        Err(e) => {
            let fail = doc.fail();
            let _ = writeln!(ctx.out, "\n  {fail} {e}");
            if e.0.contains("另一条 cdtk 会话占用设备") {
                return Ok(3);
            }
            None
        }
    };

    // 4. 回环网络
    let net_ok = check_loopback(&mut doc, ctx).await;

    if net_ok {
        // 5. 握手
        check_handshake(&mut doc, ctx, record.as_ref()).await;
        // 6. 建隧道
        check_tunnel(&mut doc, ctx).await;
    }

    drop(lock);
    Ok(print_summary(&doc, ctx))
}

async fn check_loopback(doc: &mut Doctor, ctx: &mut Ctx) -> bool {
    let sec = if doc.is_zh {
        format!("4. 检查本地回环网络通道 ({}:{}):", doc.host, doc.port)
    } else {
        format!(
            "4. Checking Loopback Network Connectivity ({}:{}):",
            doc.host, doc.port
        )
    };
    let _ = writeln!(ctx.out, "\n{BOLD}{sec}{RESET}");
    let pass = doc.pass();
    let fail = doc.fail();
    let warn = doc.warn();
    let mut preferred = doc.port;
    doc.tried_ports = vec![preferred];

    if let Some(cached) = rsd::read_port_cache(&doc.host) {
        if cached != preferred {
            if rsd::tcp_probe(&doc.host, cached, Duration::from_millis(400)).await {
                doc.port = cached;
                preferred = cached;
                doc.tried_ports = vec![preferred];
            } else {
                doc.tried_ports.push(cached);
            }
        }
    }
    let tcp_ok = rsd::tcp_probe(&doc.host, preferred, Duration::from_secs(2)).await;
    if !tcp_ok {
        let msg = if doc.is_zh {
            format!("端口 {preferred} 拒连，正在扫描 RSD listener 端口...")
        } else {
            format!("Port {preferred} refused; scanning for the RSD listener...")
        };
        let _ = writeln!(ctx.out, "  {warn} {msg}");
        let skip = doc.tried_ports.clone();
        if let Some(found) = rsd::scan_for_rsd_port(&doc.host, &skip).await {
            doc.port = found;
            let w = if doc.is_zh {
                format!("RSD listener 已漂移到端口 {found}（首选 {preferred}）")
            } else {
                format!("RSD listener drifted to port {found} (preferred {preferred})")
            };
            doc.warnings.push((
                w,
                if doc.is_zh {
                    format!(
                        "cdtk 已自动使用 {found}；下次任意 cdtk 命令会把它写进端口缓存，或 export CDTK_RSD_PORT={found}"
                    )
                } else {
                    format!(
                        "cdtk uses {found} automatically and will cache it; or export CDTK_RSD_PORT={found}"
                    )
                },
            ));
            let ok_msg = if doc.is_zh {
                format!("端口漂移已自动修复，连通 {}:{found}", doc.host)
            } else {
                format!("Port reachable after drift: {}:{found}", doc.host)
            };
            let _ = writeln!(ctx.out, "  {pass} {ok_msg}");
        } else {
            let err = if doc.is_zh {
                format!("无法连接到回环端口 ({}:{preferred})", doc.host)
            } else {
                format!("Cannot connect to loopback port ({}:{preferred})", doc.host)
            };
            let _ = writeln!(ctx.out, "  {fail} {err}");
            let tried = format!("{:?}", doc.tried_ports);
            doc.errors.push((
                doc.t(
                    "回环端口上没有 RSD listener（remoted 的 listener 已关闭）",
                    "No RSD listener on the loopback port (remoted listener closed)",
                )
                .to_string(),
                if doc.is_zh {
                    format!(
                        "已尝试端口 {tried}，失败原因: connection refused on every scanned port\n\
      端口漂移：listener 换了端口，cdtk 会自动发现，也可用 CDTK_RSD_PORT 显式指定；\n\
      全线无 listener：remoted 已关掉监听（双身份 re-attach / 锁屏挂起），\n\
      唯一可靠恢复是用数据线重插 USB；重启手机与解锁都无效。"
                    )
                } else {
                    format!(
                        "Tried {tried}. Reason: connection refused on every scanned port\n\
      Port drift: the listener moved — cdtk auto-discovers it, or set CDTK_RSD_PORT.\n\
      No listener anywhere: remoted closed it (dual-identity re-attach / lock-screen suspend).\n\
      Only reliable recovery is replugging USB; reboot/iOS unlock do NOT help."
                    )
                },
            ));
            return false;
        }
    } else {
        let ok_msg = if doc.is_zh {
            format!("本地回环端口连通成功 ({}:{preferred})", doc.host)
        } else {
            format!("Loopback port reachable ({}:{preferred})", doc.host)
        };
        let _ = writeln!(ctx.out, "  {pass} {ok_msg}");
    }

    let fp_ok = pairing::rsd_fingerprint(&doc.host, doc.port, Duration::from_millis(1500)).await;
    if fp_ok {
        let msg = if doc.is_zh {
            format!("RSD listener 在端口 {} 正常回 RPPairing 握手", doc.port)
        } else {
            format!("RSD listener answers RPPairing on {}", doc.port)
        };
        let _ = writeln!(ctx.out, "  {pass} {msg}");
        return true;
    }
    let msg = doc.t(
        "TCP 连上了但收不到 RPPairing 回包（reflect 活着，remoted 不应答）",
        "TCP connected but no RPPairing reply (reflect alive, remoted silent)",
    );
    let _ = writeln!(ctx.out, "  {fail} {msg}");
    let tried = format!("{:?}", doc.tried_ports);
    doc.errors.push((
        doc.t(
            "回环端口上没有 RSD listener（remoted 的 listener 已关闭）",
            "No RSD listener on the loopback port (remoted listener closed)",
        )
        .to_string(),
        if doc.is_zh {
            format!("已尝试端口 {tried}，失败原因: TCP accepted but 0 bytes on RPPairing handshake")
        } else {
            format!("Tried {tried}. Reason: TCP accepted but 0 bytes on RPPairing handshake")
        },
    ));
    false
}

async fn check_handshake(doc: &mut Doctor, ctx: &mut Ctx, record: Option<&PairingRecord>) {
    let sec = if doc.is_zh {
        "5. 检查与 iOS 内核 Remote Services 握手通信:"
    } else {
        "5. Checking Handshake with iOS Remote Services:"
    };
    let _ = writeln!(ctx.out, "\n{BOLD}{sec}{RESET}");
    let pass = doc.pass();
    let fail = doc.fail();
    let warn = doc.warn();
    let Some(record) = record else {
        let warn_msg = doc.t(
            "跳过底层握手测试 (前置配对文件缺失)",
            "Skipped remote handshake (missing pairing record)",
        );
        let _ = writeln!(ctx.out, "  {warn} {warn_msg}");
        doc.warnings.push((
            doc.t("已跳过握手检查", "Skipped handshake").to_string(),
            doc.t(
                "提供配对文件以测试握手",
                "Provide pairing file to test handshake",
            )
            .to_string(),
        ));
        return;
    };

    let h_uuid = pairing::host_handshake_uuid(record);
    let same = h_uuid == record.identifier;
    let lbl = doc.t(
        "RSD 握手身份与配对记录一致",
        "RSD handshake identity matches pairing record",
    );
    let short: String = h_uuid.chars().take(8).collect();
    let _ = writeln!(
        ctx.out,
        "  {} {lbl} ({short}…)",
        if same { pass.as_str() } else { fail.as_str() }
    );
    if !same {
        doc.errors.push((
            doc.t(
                "RSD 握手 UUID 与配对身份不一致（会触发 remoted re-attach）",
                "RSD handshake UUID differs from the pairing identity (triggers remoted re-attach)",
            )
            .to_string(),
            doc.t(
                "配对记录里没有可用的 identifier；可用 CDTK_HOST_UUID 显式指定配对标识符。",
                "The pairing record has no usable identifier; set CDTK_HOST_UUID to the pairing identifier.",
            )
            .to_string(),
        ));
    }

    let connect = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::TcpStream::connect((doc.host.as_str(), doc.port)),
    )
    .await;
    let stream = match connect {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            let msg = if doc.is_zh {
                format!("苹果底层握手失败: {e}")
            } else {
                format!("Apple protocol handshake failed: {e}")
            };
            let _ = writeln!(ctx.out, "  {fail} {msg}");
            doc.errors.push((
                doc.t("协议握手异常", "Handshake error").to_string(),
                format!("{e}"),
            ));
            return;
        }
        Err(_) => {
            let msg = doc.t("苹果底层握手失败: timeout", "Apple protocol handshake failed: timeout");
            let _ = writeln!(ctx.out, "  {fail} {msg}");
            doc.errors.push((
                doc.t("协议握手超时", "Handshake timeout").to_string(),
                doc.t(
                    "请确认光纤配对记录匹配本机，并保持屏幕解锁。",
                    "Ensure the pairing record matches this device and the screen stays unlocked.",
                )
                .to_string(),
            ));
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    let mut stream = stream;
    match tokio::time::timeout(Duration::from_secs(10), pairing::do_pair_verify(&mut stream, record)).await {
        Ok(Ok(vr)) => {
            let h_ok = doc.t(
                "苹果底层 Pair-Verify 协议握手成功 (PSK 协商正常)",
                "Apple Pair-Verify protocol handshake successful (PSK negotiated)",
            );
            let _ = writeln!(ctx.out, "  {pass} {h_ok}");
            let info = doc.t(
                "Pair-Verify 已通过；开发者模式状态未在此校验",
                "Pair-Verify succeeded; Developer Mode state is NOT verified here",
            );
            let _ = writeln!(ctx.out, "  ℹ️  {info}");
            doc.tunnel_conn = Some((stream, vr));
        }
        Ok(Err(e)) => {
            let err_str = e.0.clone();
            let msg = if doc.is_zh {
                format!("苹果底层握手失败: {err_str}")
            } else {
                format!("Apple protocol handshake failed: {err_str}")
            };
            let _ = writeln!(ctx.out, "  {fail} {msg}");
            let lower = err_str.to_lowercase();
            if lower.contains("reset") || lower.contains("broken pipe") {
                doc.errors.push((
                    doc.t("握手连接被系统内核重置", "Connection reset by iOS kernel").to_string(),
                    if doc.is_zh {
                        "请确认：① iPhone 屏幕已点亮并解锁；②【设置 ➡️ 隐私与安全性 ➡️ 开发者模式】已开启！"
                            .into()
                    } else {
                        "Please check:\n      1. Unlock your iPhone and keep the screen awake;\n      2. Confirm [Settings -> Privacy & Security -> Developer Mode] is ON!"
                            .into()
                    },
                ));
            } else {
                doc.errors.push((
                    if doc.is_zh {
                        format!("协议握手异常: {err_str}")
                    } else {
                        format!("Handshake error: {err_str}")
                    },
                    doc.t(
                        "请确认配对记录是否来自本台 iPhone，并确保屏幕保持常亮解锁。",
                        "Ensure the pairing record matches this device and screen remains unlocked.",
                    )
                    .to_string(),
                ));
            }
        }
        Err(_) => {
            let msg = if doc.is_zh {
                "苹果底层握手失败: timeout"
            } else {
                "Apple protocol handshake failed: timeout"
            };
            let _ = writeln!(ctx.out, "  {fail} {msg}");
            doc.errors.push((
                doc.t("协议握手超时", "Handshake timeout").to_string(),
                doc.t(
                    "请确认配对记录是否来自本台 iPhone，并确保屏幕保持常亮解锁。",
                    "Ensure the pairing record matches this device and screen remains unlocked.",
                )
                .to_string(),
            ));
        }
    }
}

async fn check_tunnel(doc: &mut Doctor, ctx: &mut Ctx) {
    let sec = if doc.is_zh {
        "6. 真实隧道建立探测 (createListener):"
    } else {
        "6. Establishing Real Tunnel (createListener):"
    };
    let _ = writeln!(ctx.out, "\n{BOLD}{sec}{RESET}");
    let pass = doc.pass();
    let fail = doc.fail();
    let warn = doc.warn();
    let Some((mut stream, vr)) = doc.tunnel_conn.take() else {
        let w = if doc.is_zh {
            "已跳过：前置握手未完成"
        } else {
            "Skipped: handshake did not complete"
        };
        let _ = writeln!(ctx.out, "  {warn} {w}");
        return;
    };
    match tokio::time::timeout(Duration::from_secs(15), pairing::create_listener(&mut stream, &vr)).await {
        Ok(Ok(port)) => {
            let msg = if doc.is_zh {
                format!("隧道监听器已在设备端创建（端口 {port}），加密通道实测可用")
            } else {
                format!("Tunnel listener created on device (port {port}) — encrypted channel verified")
            };
            let _ = writeln!(ctx.out, "  {pass} {msg}");
        }
        Ok(Err(e)) => {
            let err_str = if e.0.is_empty() {
                "createListener error".to_string()
            } else {
                e.0.clone()
            };
            let lower = err_str.to_lowercase();
            let zero_bytes = rsd::is_stale_pairing_failure(&e)
                || lower.contains("0 bytes")
                || lower.contains("stale-eof")
                || lower.contains("early eof")
                || lower.contains("unexpected end");
            if zero_bytes {
                let msg = if doc.is_zh {
                    "Pair-Verify 已通过，但设备对一切加密请求直接断连（0 字节）"
                } else {
                    "Pair-Verify passed, but the device tears down every encrypted request (0 bytes)"
                };
                let _ = writeln!(ctx.out, "  {fail} {msg}");
                doc.errors.push((
                    doc.t(
                        "配对记录已失配：设备端已经没有这条 host 注册，拒绝用它派生隧道密钥",
                        "Pairing record is stale: the device no longer has this host registered, so it refuses to derive tunnel keys from it",
                    )
                    .to_string(),
                    if doc.is_zh {
                        "这一层 Pair-Verify 抓不到 —— 它只验 host 签名，不查设备端有没有这条 host 记录。\n\
      常见起因：导出记录之后设过或改过锁屏密码，或恢复系统 / 重新配对过。\n\
      这不是回环问题，重插 USB、重启手机都不会有用。\n\
      ① 用 StikPair 重新导出配对文件（要在改密码之后导）；\n\
      ② 覆盖 /root/.cdtk/pairing/ 下的配对文件并 chmod 600；\n\
      ③ 确认身份确实换成了新的一条。"
                            .into()
                    } else {
                        "This layer cannot be caught by Pair-Verify — it only checks the host signature.\n\
      Usual cause: the lock-screen passcode was set or changed after the record was exported, or the phone was restored / re-paired.\n\
      This is NOT a loopback problem — replugging USB and rebooting will not help.\n\
      1) Re-export the pairing file from StikPair (after the passcode change);\n\
      2) Copy the new plist to /root/.cdtk/pairing/ and chmod 600;\n\
      3) Confirm the identity really changed."
                            .into()
                    },
                ));
            } else {
                let msg = if doc.is_zh {
                    format!("隧道创建失败: {err_str}")
                } else {
                    format!("Tunnel creation failed: {err_str}")
                };
                let _ = writeln!(ctx.out, "  {fail} {msg}");
                doc.errors.push((
                    if doc.is_zh {
                        format!("createListener 异常: {err_str}")
                    } else {
                        format!("createListener error: {err_str}")
                    },
                    doc.t(
                        "若配对记录可能变过，重新导出并装入；否则重插一次数据线。",
                        "Re-export the pairing file if the record may have changed; otherwise re-plug the USB cable.",
                    )
                    .to_string(),
                ));
            }
        }
        Err(_) => {
            let msg = if doc.is_zh {
                "设备收下了建隧道请求但一直没有回包（超时）"
            } else {
                "Device accepted the tunnel request but never replied (timeout)"
            };
            let _ = writeln!(ctx.out, "  {fail} {msg}");
            doc.errors.push((
                doc.t("隧道创建超时", "Tunnel creation timed out").to_string(),
                doc.t(
                    "请保持屏幕解锁；若持续失败，用数据线重插一次刷新 paired-host 事件。",
                    "Keep the screen unlocked; if it persists, re-plug the USB cable to refresh the paired-host event.",
                )
                .to_string(),
            ));
        }
    }
}

fn print_summary(doc: &Doctor, ctx: &mut Ctx) -> i32 {
    let _ = writeln!(ctx.out, "\n{}", "=".repeat(66));
    if !doc.errors.is_empty() {
        let title = if doc.is_zh {
            format!("❌ 体检发现 {} 项致命硬故障！", doc.errors.len())
        } else {
            format!("❌ Detected {} fatal error(s)!", doc.errors.len())
        };
        let _ = writeln!(ctx.out, "{BOLD}{RED}{title}{RESET}\n");
        for (idx, (desc, fix)) in doc.errors.iter().enumerate() {
            if doc.is_zh {
                let _ = writeln!(ctx.out, "{BOLD}{}. 阻断性问题:{RESET} {desc}", idx + 1);
                let _ = writeln!(ctx.out, "   {CYAN}👉 修复建议/命令:{RESET}");
            } else {
                let _ = writeln!(ctx.out, "{BOLD}{}. Fatal Error:{RESET} {desc}", idx + 1);
                let _ = writeln!(ctx.out, "   {CYAN}👉 Fix Action / Command:{RESET}");
            }
            for line in fix.split('\n') {
                let _ = writeln!(ctx.out, "      {line}");
            }
            let _ = writeln!(ctx.out);
        }
    }
    if !doc.warnings.is_empty() {
        let title = if doc.is_zh {
            format!("⚠️  检测到 {} 项安全/可选优化项：", doc.warnings.len())
        } else {
            format!("⚠️  Detected {} warning(s):", doc.warnings.len())
        };
        let _ = writeln!(ctx.out, "{BOLD}{YELLOW}{title}{RESET}\n");
        for (idx, (desc, fix)) in doc.warnings.iter().enumerate() {
            if doc.is_zh {
                let _ = writeln!(ctx.out, "{BOLD}{}. 告警信息:{RESET} {desc}", idx + 1);
                let _ = writeln!(ctx.out, "   {CYAN}👉 处理建议:{RESET}");
            } else {
                let _ = writeln!(ctx.out, "{BOLD}{}. Warning:{RESET} {desc}", idx + 1);
                let _ = writeln!(ctx.out, "   {CYAN}👉 Action:{RESET}");
            }
            for line in fix.split('\n') {
                let _ = writeln!(ctx.out, "      {line}");
            }
            let _ = writeln!(ctx.out);
        }
    }
    if doc.errors.is_empty() {
        if doc.is_zh {
            let cong = "🎉 全套核心环境体检通过，CDTK 已就绪！";
            let _ = writeln!(ctx.out, "{BOLD}{GREEN}{cong}{RESET}\n");
            let _ = writeln!(ctx.out, "您现在可以直接在终端执行以下命令：");
            let _ = writeln!(ctx.out, "  • cdtk diag hw           # 直读真实出厂容量与电池充放电循环");
            let _ = writeln!(ctx.out, "  • cdtk crash list        # 抓取全系统底层内核崩溃堆栈");
            let _ = writeln!(ctx.out, "  • cdtk profile list      # 免密码免弹窗管理系统描述文件");
            let _ = writeln!(ctx.out, "  • cdtk install list      # 枚举已安装应用元数据与免电脑侧载");
            let _ = writeln!(ctx.out, "  • cdtk ctrl procs        # 列出系统正在运行的前后台进程");
        } else {
            let cong = "🎉 All core checks passed. CDTK is ready!";
            let _ = writeln!(ctx.out, "{BOLD}{GREEN}{cong}{RESET}\n");
            let _ = writeln!(ctx.out, "You can run any of the following commands in terminal:");
            let _ = writeln!(ctx.out, "  • cdtk diag hw           # Read factory capacity & battery cycle counts");
            let _ = writeln!(ctx.out, "  • cdtk crash list        # Inspect system-wide .ips crash reports");
            let _ = writeln!(ctx.out, "  • cdtk profile list      # Silently inspect configuration profiles");
            let _ = writeln!(ctx.out, "  • cdtk install list      # List installed apps & metadata");
            let _ = writeln!(ctx.out, "  • cdtk ctrl procs        # Enumerate running processes & PIDs");
        }
        let _ = writeln!(ctx.out);
        0
    } else {
        1
    }
}