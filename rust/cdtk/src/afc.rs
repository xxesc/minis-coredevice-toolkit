//! AFC (Apple File Conduit) client over an RSD lockdown service connection + HouseArrest helper.

use crate::error::{Error, Result};
use crate::rsd::Rsd;
use crate::service::ServiceConn;

pub const MAGIC: &[u8; 8] = b"CFA6LPAA";

const OP_STATUS: u64 = 0x01;
const OP_DATA: u64 = 0x02;
const OP_READ_DIR: u64 = 3;
const OP_REMOVE_PATH: u64 = 8;
const OP_MAKE_DIR: u64 = 9;
const OP_GET_FILE_INFO: u64 = 10;
const OP_FILE_OPEN: u64 = 13;
#[allow(dead_code)]
const OP_FILE_OPEN_RES: u64 = 14;
const OP_READ: u64 = 15;
const OP_WRITE: u64 = 16;
const OP_FILE_CLOSE: u64 = 20;
const OP_RENAME_PATH: u64 = 24;
const OP_REMOVE_PATH_AND_CONTENTS: u64 = 0x22;

const MODE_RDONLY: u64 = 1;
const MODE_WRONLY: u64 = 3;

const READ_CHUNK: usize = 1024 * 1024;
const WRITE_CHUNK: usize = 512 * 1024;

pub struct Afc {
    pub svc: ServiceConn,
    packet_num: u64,
}

fn afc_status_text(status: u64) -> &'static str {
    match status {
        0 => "SUCCESS",
        1 => "UNKNOWN_ERROR",
        2 => "OP_HEADER_INVALID",
        3 => "NO_RESOURCES",
        4 => "READ_ERROR",
        5 => "WRITE_ERROR",
        6 => "UNKNOWN_PACKET_TYPE",
        7 => "INVALID_ARG",
        8 => "OBJECT_NOT_FOUND",
        9 => "OBJECT_IS_DIR",
        10 => "PERM_DENIED",
        11 => "SERVICE_NOT_CONNECTED",
        12 => "OP_TIMEOUT",
        13 => "TOO_MUCH_DATA",
        14 => "END_OF_DATA",
        15 => "OP_NOT_SUPPORTED",
        16 => "OBJECT_EXISTS",
        17 => "OBJECT_BUSY",
        18 => "NO_SPACE_LEFT",
        19 => "OP_WOULD_BLOCK",
        20 => "IO_ERROR",
        21 => "OP_INTERRUPTED",
        22 => "OP_IN_PROGRESS",
        23 => "INTERNAL_ERROR",
        31 => "NO_MEM",
        32 => "NOT_ENOUGH_DATA",
        33 => "DIR_NOT_EMPTY",
        _ => "未知错误",
    }
}

fn cstr(path: &str) -> Vec<u8> {
    let mut v = path.as_bytes().to_vec();
    v.push(0);
    v
}

impl Afc {
    pub fn new(svc: ServiceConn) -> Self {
        Afc { svc, packet_num: 0 }
    }

    async fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        self.svc.conn.read_exact(buf).await
    }

    /// Sends one AFC packet and collects the full reply (handles multi-packet replies).
    async fn send_and_wait(&mut self, op: u64, payload: &[u8]) -> Result<(u64, Vec<u8>)> {
        self.packet_num += 1;
        let total = 40 + payload.len() as u64;
        let mut hdr = Vec::with_capacity(40);
        hdr.extend_from_slice(MAGIC);
        hdr.extend_from_slice(&total.to_le_bytes());
        hdr.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        hdr.extend_from_slice(&self.packet_num.to_le_bytes());
        hdr.extend_from_slice(&op.to_le_bytes());
        self.svc.conn.write_all(&hdr).await?;
        if !payload.is_empty() {
            self.svc.conn.write_all(payload).await?;
        }

        // 读第一包
        let mut rh = [0u8; 40];
        self.read_exact(&mut rh).await?;
        if &rh[0..8] != MAGIC {
            return Err(Error("AFC 响应 magic 不匹配".into()));
        }
        let entire = u64::from_le_bytes(rh[8..16].try_into().unwrap());
        let this_len = u64::from_le_bytes(rh[16..24].try_into().unwrap());
        let mut rop = u64::from_le_bytes(rh[32..40].try_into().unwrap());
        if this_len > 512 * 1024 * 1024 {
            return Err(Error(format!("AFC 响应包过大: {this_len}")));
        }
        let mut data = vec![0u8; this_len as usize];
        if this_len > 0 {
            self.read_exact(&mut data).await?;
        }
        let mut received = 40 + this_len;
        while received < entire {
            let mut h2 = [0u8; 40];
            self.read_exact(&mut h2).await?;
            let tl = u64::from_le_bytes(h2[16..24].try_into().unwrap());
            let mut chunk = vec![0u8; tl as usize];
            if tl > 0 {
                self.read_exact(&mut chunk).await?;
            }
            data.extend_from_slice(&chunk);
            received += 40 + tl;
        }
        if rop == OP_STATUS {
            if data.len() >= 8 {
                let st = u64::from_le_bytes(data[0..8].try_into().unwrap());
                if st != 0 {
                    return Err(Error(format!("AFC 错误: {} ({st})", afc_status_text(st))));
                }
            }
            rop = OP_DATA;
        }
        Ok((rop, data))
    }

    async fn do_op(&mut self, op: u64, payload: &[u8]) -> Result<Vec<u8>> {
        let (_rop, data) = self.send_and_wait(op, payload).await?;
        Ok(data)
    }

    pub async fn listdir(&mut self, path: &str) -> Result<Vec<String>> {
        let data = self.do_op(OP_READ_DIR, &cstr(path)).await?;
        let mut out = Vec::new();
        let mut cur = Vec::new();
        for &b in &data {
            if b == 0 {
                if !cur.is_empty() {
                    out.push(String::from_utf8_lossy(&cur).to_string());
                    cur.clear();
                }
            } else {
                cur.push(b);
            }
        }
        Ok(out)
    }

    /// GET_FILE_INFO → null-terminated key/value pairs。
    pub async fn stat(&mut self, path: &str) -> Result<plist::Dictionary> {
        let data = self.do_op(OP_GET_FILE_INFO, &cstr(path)).await?;
        let mut parts: Vec<String> = Vec::new();
        let mut cur = Vec::new();
        for &b in &data {
            if b == 0 {
                if !cur.is_empty() {
                    parts.push(String::from_utf8_lossy(&cur).to_string());
                    cur.clear();
                }
            } else {
                cur.push(b);
            }
        }
        let mut d = plist::Dictionary::new();
        let mut i = 0;
        while i + 1 < parts.len() {
            d.insert(parts[i].clone(), plist::Value::String(parts[i + 1].clone()));
            i += 2;
        }
        Ok(d)
    }

    pub async fn exists(&mut self, path: &str) -> bool {
        self.stat(path).await.is_ok()
    }

    pub async fn is_dir(&mut self, path: &str) -> bool {
        self.stat(path)
            .await
            .ok()
            .and_then(|d| d.get("st_ifmt").and_then(|v| v.as_string()).map(|s| s == "S_IFDIR"))
            .unwrap_or(false)
    }

    pub async fn fopen(&mut self, path: &str, mode: u64) -> Result<u64> {
        let mut payload = Vec::with_capacity(8 + path.len() + 1);
        payload.extend_from_slice(&mode.to_le_bytes());
        payload.extend_from_slice(&cstr(path));
        let (_op, data) = self.send_and_wait(OP_FILE_OPEN, &payload).await?;
        if data.len() < 8 {
            return Err(Error(format!("AFC 打开文件失败（无句柄返回）: {path}")));
        }
        Ok(u64::from_le_bytes(data[0..8].try_into().unwrap()))
    }

    pub async fn fclose(&mut self, handle: u64) -> Result<()> {
        let data = self.do_op(OP_FILE_CLOSE, &handle.to_le_bytes()).await?;
        let _ = data;
        Ok(())
    }

    pub async fn fread_chunk(&mut self, handle: u64, size: usize) -> Result<Vec<u8>> {
        let mut payload = Vec::with_capacity(16);
        payload.extend_from_slice(&handle.to_le_bytes());
        payload.extend_from_slice(&(size as u64).to_le_bytes());
        self.do_op(OP_READ, &payload).await
    }

    pub async fn fwrite_chunk(&mut self, handle: u64, chunk: &[u8]) -> Result<()> {
        let mut payload = Vec::with_capacity(8 + chunk.len());
        payload.extend_from_slice(&handle.to_le_bytes());
        payload.extend_from_slice(chunk);
        let _ = self.send_and_wait(OP_WRITE, &payload).await?;
        Ok(())
    }

    pub async fn get_file_contents(&mut self, path: &str) -> Result<Vec<u8>> {
        let st = self.stat(path).await?;
        let ifmt = st.get("st_ifmt").and_then(|v| v.as_string()).unwrap_or("");
        if ifmt != "S_IFREG" {
            return Err(Error(format!("不是普通文件: {path} ({ifmt})")));
        }
        let size: usize = st
            .get("st_size")
            .and_then(|v| v.as_string())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let h = self.fopen(path, MODE_RDONLY).await?;
        let res = self.read_all_handle(h, size).await;
        let _ = self.fclose(h).await;
        res
    }

    async fn read_all_handle(&mut self, h: u64, size: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(size.min(16 * 1024 * 1024));
        let mut remaining = size;
        while remaining > 0 {
            let want = remaining.min(READ_CHUNK);
            let chunk = self.fread_chunk(h, want).await?;
            if chunk.is_empty() {
                break;
            }
            remaining = remaining.saturating_sub(chunk.len());
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// 流式读取到本地文件（不把整个文件放内存）。
    pub async fn pull(&mut self, remote: &str, local: &str) -> Result<u64> {
        let st = self.stat(remote).await?;
        let size: u64 = st
            .get("st_size")
            .and_then(|v| v.as_string())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let h = self.fopen(remote, MODE_RDONLY).await?;
        let mut file = tokio::fs::File::create(local).await?;
        let mut remaining = size;
        let mut total = 0u64;
        let mut read_err: Option<Error> = None;
        while remaining > 0 {
            let want = (remaining as usize).min(READ_CHUNK);
            match self.fread_chunk(h, want).await {
                Ok(chunk) if !chunk.is_empty() => {
                    use tokio::io::AsyncWriteExt;
                    if let Err(e) = file.write_all(&chunk).await {
                        read_err = Some(Error(e.to_string()));
                        break;
                    }
                    total += chunk.len() as u64;
                    remaining = remaining.saturating_sub(chunk.len() as u64);
                }
                Ok(_) => break,
                Err(e) => {
                    read_err = Some(e);
                    break;
                }
            }
        }
        drop(file);
        let _ = self.fclose(h).await;
        if let Some(e) = read_err {
            return Err(e);
        }
        Ok(total)
    }

    pub async fn set_file_contents(&mut self, path: &str, data: &[u8]) -> Result<()> {
        let h = self.fopen(path, MODE_WRONLY).await?;
        let mut res = Ok(());
        for chunk in data.chunks(WRITE_CHUNK) {
            if let Err(e) = self.fwrite_chunk(h, chunk).await {
                res = Err(e);
                break;
            }
        }
        let _ = self.fclose(h).await;
        res
    }

    /// 从任意异步读取源流式写入远端文件（分块，不整读进内存），返回 (写入字节数, SHA-256)。
    pub async fn write_stream<R: tokio::io::AsyncRead + Unpin>(
        &mut self,
        remote: &str,
        mut reader: R,
    ) -> Result<(u64, [u8; 32])> {
        use sha2::{Digest, Sha256};
        use tokio::io::AsyncReadExt;
        let h = self.fopen(remote, MODE_WRONLY).await?;
        let mut buf = vec![0u8; WRITE_CHUNK];
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        let mut res: Result<()> = Ok(());
        loop {
            let n = match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    res = Err(Error(e.to_string()));
                    break;
                }
            };
            hasher.update(&buf[..n]);
            total += n as u64;
            if let Err(e) = self.fwrite_chunk(h, &buf[..n]).await {
                res = Err(e);
                break;
            }
        }
        let _ = self.fclose(h).await;
        res?;
        Ok((total, hasher.finalize().into()))
    }

    /// 流式计算远端普通文件的大小与 SHA-256，用于回读校验而不把文件整读进内存。
    pub async fn sha256_remote(&mut self, remote: &str) -> Result<(u64, [u8; 32])> {
        use sha2::{Digest, Sha256};
        let st = self.stat(remote).await?;
        let ifmt = st.get("st_ifmt").and_then(|v| v.as_string()).unwrap_or("");
        if ifmt != "S_IFREG" {
            return Err(Error(format!("不是普通文件: {remote} ({ifmt})")));
        }
        let size: u64 = st
            .get("st_size")
            .and_then(|v| v.as_string())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let h = self.fopen(remote, MODE_RDONLY).await?;
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        let mut remaining = size;
        let mut res: Result<()> = Ok(());
        while remaining > 0 {
            let want = (remaining as usize).min(READ_CHUNK);
            match self.fread_chunk(h, want).await {
                Ok(chunk) if !chunk.is_empty() => {
                    hasher.update(&chunk);
                    total += chunk.len() as u64;
                    remaining = remaining.saturating_sub(chunk.len() as u64);
                }
                Ok(_) => break,
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }
        let _ = self.fclose(h).await;
        res?;
        Ok((total, hasher.finalize().into()))
    }

    /// 流式上传本地文件到设备（分块，低内存）。
    pub async fn push(&mut self, local: &str, remote: &str) -> Result<u64> {
        use tokio::io::AsyncReadExt;
        let mut f = tokio::fs::File::open(local).await?;
        let h = self.fopen(remote, MODE_WRONLY).await?;
        let mut buf = vec![0u8; WRITE_CHUNK];
        let mut total = 0u64;
        let mut res: Result<()> = Ok(());
        loop {
            let n = match f.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    res = Err(Error(e.to_string()));
                    break;
                }
            };
            if let Err(e) = self.fwrite_chunk(h, &buf[..n]).await {
                res = Err(e);
                break;
            }
            total += n as u64;
        }
        let _ = self.fclose(h).await;
        res?;
        Ok(total)
    }

    pub async fn mkdir(&mut self, path: &str) -> Result<()> {
        let _ = self.do_op(OP_MAKE_DIR, &cstr(path)).await?;
        Ok(())
    }

    pub async fn makedirs(&mut self, path: &str) -> Result<()> {
        if path == "/" || path.is_empty() {
            return Ok(());
        }
        if self.exists(path).await {
            return Ok(());
        }
        let parent = match path.trim_end_matches('/').rsplit_once('/') {
            Some(("", _)) => "/",
            Some((p, _)) => p,
            None => "",
        };
        if !parent.is_empty() && parent != path {
            Box::pin(self.makedirs(parent)).await?;
        }
        match self.mkdir(path).await {
            Ok(()) => Ok(()),
            Err(e) => {
                if self.exists(path).await {
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }

    pub async fn remove(&mut self, path: &str) -> Result<()> {
        let _ = self.do_op(OP_REMOVE_PATH, &cstr(path)).await?;
        Ok(())
    }

    pub async fn remove_recursive(&mut self, path: &str) -> Result<()> {
        match self.do_op(OP_REMOVE_PATH_AND_CONTENTS, &cstr(path)).await {
            Ok(_) => Ok(()),
            Err(e) => {
                // 回退：深度优先删除
                if self.is_dir(path).await {
                    for name in self.listdir(path).await.unwrap_or_default() {
                        if name == "." || name == ".." || name.is_empty() {
                            continue;
                        }
                        let child = format!("{}/{}", path.trim_end_matches('/'), name);
                        Box::pin(self.remove_recursive(&child)).await?;
                    }
                }
                match self.remove(path).await {
                    Ok(()) => Ok(()),
                    Err(e2) => {
                        if e2.0.contains("OBJECT_NOT_FOUND") {
                            Ok(())
                        } else {
                            Err(e)
                        }
                    }
                }
            }
        }
    }

    pub async fn rename(&mut self, src: &str, dst: &str) -> Result<()> {
        let mut payload = cstr(src);
        payload.extend_from_slice(&cstr(dst));
        let _ = self.do_op(OP_RENAME_PATH, &payload).await?;
        Ok(())
    }

    pub async fn get_size(&mut self, path: &str) -> Option<u64> {
        self.stat(path)
            .await
            .ok()
            .and_then(|d| d.get("st_size").and_then(|v| v.as_string()).and_then(|s| s.parse().ok()))
    }
}

pub const AFC_RSD_SERVICE: &str = "com.apple.afc.shim.remote";
pub const HOUSE_ARREST_RSD_SERVICE: &str = "com.apple.mobile.house_arrest.shim.remote";

pub async fn open_media_afc(rsd: &Rsd) -> Result<Afc> {
    let svc = rsd.start_lockdown_service(AFC_RSD_SERVICE).await?;
    Ok(Afc::new(svc))
}

/// 打开应用沙盒（HouseArrest，先 VendContainer 再回退 VendDocuments）。
pub async fn open_app_afc(rsd: &Rsd, bundle_id: &str) -> Result<(Afc, &'static str)> {
    let mut svc = rsd.start_lockdown_service(HOUSE_ARREST_RSD_SERVICE).await?;
    let mut first_err: Option<Error> = None;
    for (cmd, mode) in [("VendContainer", "container"), ("VendDocuments", "documents")] {
        let mut req = plist::Dictionary::new();
        req.insert("Command".into(), plist::Value::String(cmd.into()));
        req.insert("Identifier".into(), plist::Value::String(bundle_id.into()));
        match svc.send_recv_plist(&plist::Value::Dictionary(req)).await {
            Ok(resp) => {
                let err = resp
                    .as_dictionary()
                    .and_then(|d| d.get("Error"))
                    .and_then(|v| v.as_string().map(|s| s.to_string()));
                if err.is_some() {
                    first_err = Some(Error(format!("{cmd} 被拒: {}", err.unwrap())));
                    // 回退需要新连接（服务端在报错后状态未知）
                    drop(svc);
                    svc = rsd.start_lockdown_service(HOUSE_ARREST_RSD_SERVICE).await?;
                    continue;
                }
                return Ok((Afc::new(svc), mode));
            }
            Err(e) => {
                first_err = Some(e);
                svc = rsd.start_lockdown_service(HOUSE_ARREST_RSD_SERVICE).await?;
            }
        }
    }
    Err(Error(format!(
        "无法访问应用 {bundle_id} 的沙盒: {}",
        first_err.map(|e| e.0).unwrap_or_else(|| "VendContainer/VendDocuments 均失败".into())
    )))
}