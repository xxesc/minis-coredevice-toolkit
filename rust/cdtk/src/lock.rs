//! Cross-process session lock (flock) — remoted replaces peers by source address, so only one
//! CDTK RSD session may run at a time.

use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::util::{env_f64, env_str};

pub struct SessionLock {
    file: File,
}

impl SessionLock {
    pub async fn acquire() -> Result<SessionLock> {
        let path = env_str("CDTK_LOCK_FILE").unwrap_or_else(|| "/tmp/.cdtk_session.lock".into());
        let timeout = env_f64("CDTK_LOCK_TIMEOUT", 120.0, Some(0.0), true);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        let fd = file.as_raw_fd();
        let deadline = if timeout > 0.0 { Some(Instant::now() + Duration::from_secs_f64(timeout)) } else { None };
        let mut announced = false;
        loop {
            let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                break;
            }
            if let Some(d) = deadline {
                if Instant::now() > d {
                    return Err(Error(format!(
                        "另一条 cdtk 会话占用设备超过 {:.0}s（CDTK_LOCK_TIMEOUT 可调，0=不限时）。\n\
remoted 按源地址替换连接，两条命令同时跑会互相踩掉隧道；\n\
请等前一条结束，或先 cdtk-doctor --no-sweep 查看是否有残留会话。",
                        timeout
                    )));
                }
            }
            if !announced {
                eprintln!("[cdtk] 另一条 cdtk 会话正在使用设备，排队等待…");
                announced = true;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // 写入 pid
        use std::io::Write;
        let _ = file.set_len(0);
        let mut f = &file;
        let _ = writeln!(f, "{}", std::process::id());
        Ok(SessionLock { file })
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        unsafe {
            libc::flock(fd, libc::LOCK_UN);
        }
    }
}