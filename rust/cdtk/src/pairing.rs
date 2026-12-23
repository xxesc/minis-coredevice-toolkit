//! Pair record loading + RemotePairing (RPPairing) pair-verify / createListener.
//! Mirrors src/coredevice_session.py in the original Python implementation.

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use ed25519_dalek::{Signer, SigningKey};
use hkdf::Hkdf;
use rand::RngCore;
use serde_json::{json, Value};
use sha2::Sha512;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use x25519_dalek::{PublicKey as XPublic, StaticSecret};

use crate::error::{Error, Result};
use crate::util::*;

#[derive(Clone)]
pub struct PairingRecord {
    pub path: String,
    pub identifier: String,
    pub private_key: [u8; 32],
    pub public_key: [u8; 32],
    pub alt_irk: Vec<u8>,
}

pub fn find_pairing_file() -> Result<Option<String>> {
    if let Some(env_p) = env_str("CDTK_PAIRING_FILE") {
        if Path::new(&env_p).exists() {
            return Ok(Some(env_p));
        }
        crate::bail!("❌ CDTK_PAIRING_FILE 指向的文件不存在: {env_p}");
    }
    let mut dirs: Vec<PathBuf> = vec![
        PathBuf::from("/root/.cdtk/pairing"),
        PathBuf::from("/var/minis/workspace/cdtk"),
    ];
    if env_str("CDTK_ALLOW_CWD_PAIRING").as_deref() == Some("1") {
        if let Ok(cwd) = std::env::current_dir() {
            dirs.push(cwd);
        }
    }
    let mut candidates: Vec<(PathBuf, SystemTime)> = Vec::new();
    for d in &dirs {
        let Ok(rd) = fs::read_dir(d) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|e| e.to_str()) == Some("plist") {
                let mt = ent
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                candidates.push((p, mt));
            }
        }
    }
    candidates.sort_by(|a, b| b.1.cmp(&a.1));
    let mut valid = Vec::new();
    for (p, _) in candidates {
        let Ok(bytes) = fs::read(&p) else { continue };
        let Ok(pl) = plist_from_bytes(&bytes) else { continue };
        let Some(d) = pl.as_dictionary() else { continue };
        if d.contains_key("identifier") && d.contains_key("private_key") && d.contains_key("public_key") {
            valid.push(p);
        }
    }
    if valid.is_empty() {
        return Ok(None);
    }
    let chosen = valid.remove(0).to_string_lossy().to_string();
    if !valid.is_empty() {
        let others = valid
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!(
            "[cdtk] 发现 {} 份有效配对记录，使用最新的 {}（忽略：{}）",
            valid.len() + 1,
            chosen,
            others
        );
    }
    Ok(Some(chosen))
}

pub fn load_pairing(pairing_path: Option<&str>) -> Result<PairingRecord> {
    let target = match pairing_path {
        Some(p) => p.to_string(),
        None => find_pairing_file()?.unwrap_or_default(),
    };
    if target.is_empty() || !Path::new(&target).exists() {
        crate::bail!(
            "未找到可用的设备配对记录 (.plist)！\n安全说明：CDTK 仅从以下位置加载：\n  1. 环境变量 CDTK_PAIRING_FILE 指向文件；\n  2. 专用受控目录 /root/.cdtk/pairing/*.plist 或 /var/minis/workspace/cdtk/*.plist；\n  3. 当前工作目录（需 export CDTK_ALLOW_CWD_PAIRING=1）。\n请将配对文件存放在非云端同步目录，并设置 chmod 600。"
        );
    }
    let meta = fs::metadata(&target)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            // 尝试收紧权限；失败不阻断（安全隔离复制略，保持只读使用）
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600));
        }
    }
    let bytes = fs::read(&target)?;
    let pl = plist_from_bytes(&bytes)?;
    let Some(d) = pl.as_dictionary() else {
        crate::bail!("配对文件 {target} 格式不合规：根节点不是字典");
    };
    let ident = pstr(d, "identifier").ok_or_else(|| {
        Error(format!(
            "配对文件 {target} 格式不合规，缺少必需字段 (identifier / private_key / public_key)。\n推荐在 iOS 端使用 StikPair 导出合规配对文件。"
        ))
    })?;
    let pk = pdata(d, "private_key")
        .ok_or_else(|| Error(format!("配对文件 {target} 缺少 private_key")))?;
    let pubk = pdata(d, "public_key")
        .ok_or_else(|| Error(format!("配对文件 {target} 缺少 public_key")))?;
    if pk.len() < 32 || pubk.len() < 32 {
        crate::bail!("配对文件 {target} 的密钥长度不足 32 字节");
    }
    let mut private_key = [0u8; 32];
    private_key.copy_from_slice(&pk[..32]);
    let mut public_key = [0u8; 32];
    public_key.copy_from_slice(&pubk[..32]);
    Ok(PairingRecord {
        path: target,
        identifier: ident,
        private_key,
        public_key,
        alt_irk: pdata(d, "alt_irk").unwrap_or_default(),
    })
}

pub fn host_handshake_uuid(record: &PairingRecord) -> String {
    if let Some(raw) = env_str("CDTK_HOST_UUID") {
        if uuid::Uuid::parse_str(raw.trim()).is_ok() {
            return raw.trim().to_string();
        }
        eprintln!("[cdtk] CDTK_HOST_UUID 不是合法 UUID，已忽略: {raw:?}");
    }
    if uuid::Uuid::parse_str(record.identifier.trim()).is_ok() {
        return record.identifier.trim().to_string();
    }
    // 退回确定性的 UUID（uuid3 DNS localhost 的样式），保持各进程一致。
    let ns = uuid::Uuid::NAMESPACE_DNS;
    let hostname = fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".into());
    uuid::Uuid::new_v5(&ns, hostname.as_bytes()).to_string()
}

// ── TLV8 ─────────────────────────────────────────────────────────────────────

pub fn encode_tlv8(entries: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (t, d) in entries {
        if d.is_empty() {
            out.push(*t);
            out.push(0);
            continue;
        }
        for chunk in d.chunks(255) {
            out.push(*t);
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
    }
    out
}

pub fn decode_tlv8(data: &[u8]) -> std::collections::HashMap<u8, Vec<u8>> {
    let mut res: std::collections::HashMap<u8, Vec<u8>> = std::collections::HashMap::new();
    let mut i = 0usize;
    while i + 2 <= data.len() {
        let t = data[i];
        let l = data[i + 1] as usize;
        let end = (i + 2 + l).min(data.len());
        res.entry(t).or_default().extend_from_slice(&data[i + 2..end]);
        i += 2 + l;
    }
    res
}

// ── RPPairing framing ────────────────────────────────────────────────────────

pub async fn rp_send_plain(stream: &mut TcpStream, val: Value, seq: u64) -> Result<()> {
    let env = json!({
        "message": {"plain": {"_0": val}},
        "originatedBy": "host",
        "sequenceNumber": seq
    });
    rp_send_env(stream, &env).await
}

async fn rp_send_env(stream: &mut TcpStream, env: &Value) -> Result<()> {
    let body = serde_json::to_vec(env)?;
    let mut buf = Vec::with_capacity(11 + body.len());
    buf.extend_from_slice(b"RPPairing");
    buf.extend_from_slice(&(body.len() as u16).to_be_bytes());
    buf.extend_from_slice(&body);
    stream.write_all(&buf).await?;
    stream.flush().await?;
    Ok(())
}

/// Reads one RPPairing frame; Err with marker "stale-eof" when the peer closes before a full header
/// (the signature of a stale pairing record).
pub async fn rp_recv_env(stream: &mut TcpStream) -> Result<Value> {
    let mut magic = [0u8; 9];
    match stream.read_exact(&mut magic).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(Error("stale-eof: 0 bytes read on a total of 9 expected bytes".into()));
        }
        Err(e) => return Err(Error(e.to_string())),
    }
    if &magic != b"RPPairing" {
        crate::bail!("意外的协议头: {:?}", magic);
    }
    let mut lb = [0u8; 2];
    stream
        .read_exact(&mut lb)
        .await
        .map_err(|e| Error(format!("stale-eof: {e}")))?;
    let len = u16::from_be_bytes(lb) as usize;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

pub struct VerifyResult {
    pub psk: Vec<u8>,
    pub client_key: [u8; 32],
    pub server_key: [u8; 32],
}

fn hkdf_sha512(ikm: &[u8], salt: Option<&[u8]>, info: &[u8], out: &mut [u8]) -> Result<()> {
    let hk = Hkdf::<Sha512>::new(salt, ikm);
    hk.expand(info, out)
        .map_err(|_| Error("HKDF expand failed".into()))
}

pub async fn do_pair_verify(stream: &mut TcpStream, record: &PairingRecord) -> Result<VerifyResult> {
    // M1: handshake request
    rp_send_plain(
        stream,
        json!({"request": {"_0": {"handshake": {"_0": {
            "hostOptions": {"attemptPairVerify": true},
            "wireProtocolVersion": 19
        }}}}}),
        0,
    )
    .await?;
    let _ = rp_recv_env(stream).await?;

    // ephemeral X25519
    let mut eph_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut eph_bytes);
    let eph = StaticSecret::from(eph_bytes);
    let eph_pub = XPublic::from(&eph);
    let m1_tlv = encode_tlv8(&[(6, vec![1]), (3, eph_pub.as_bytes().to_vec())]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&m1_tlv);
    rp_send_plain(
        stream,
        json!({"event": {"_0": {"pairingData": {"_0": {
            "data": b64, "kind": "verifyManualPairing", "startNewSession": true
        }}}}}),
        1,
    )
    .await?;

    let res_m2 = rp_recv_env(stream).await?;
    let d2_b64 = res_m2["event"]["_0"]["pairingData"]["_0"]["data"]
        .as_str()
        .ok_or_else(|| Error("Pair-Verify 响应缺少 pairingData".into()))?;
    let d2 = base64::engine::general_purpose::STANDARD
        .decode(d2_b64)
        .map_err(|e| Error(e.to_string()))?;
    let m2 = decode_tlv8(&d2);
    let device_pub_bytes = m2
        .get(&3)
        .filter(|b| b.len() >= 32)
        .ok_or_else(|| Error("Pair-Verify 响应缺少设备公钥".into()))?;
    let mut device_pub = [0u8; 32];
    device_pub.copy_from_slice(&device_pub_bytes[..32]);
    let dev_x = XPublic::from(device_pub);

    let shared = eph.diffie_hellman(&dev_x);
    let shared_bytes = shared.as_bytes();
    let mut session_key = [0u8; 32];
    hkdf_sha512(
        shared_bytes,
        Some(b"Pair-Verify-Encrypt-Salt"),
        b"Pair-Verify-Encrypt-Info",
        &mut session_key,
    )?;

    let id_bytes = record.identifier.as_bytes();
    let mut sig_mat = Vec::with_capacity(64 + id_bytes.len());
    sig_mat.extend_from_slice(eph_pub.as_bytes());
    sig_mat.extend_from_slice(id_bytes);
    sig_mat.extend_from_slice(&device_pub);
    let signing_key = SigningKey::from_bytes(&record.private_key);
    let sig = signing_key.sign(&sig_mat);
    let inner = encode_tlv8(&[
        (1, id_bytes.to_vec()),
        (10, sig.to_bytes().to_vec()),
    ]);
    let cipher = ChaCha20Poly1305::new_from_slice(&session_key).map_err(|e| Error(e.to_string()))?;
    let nonce = Nonce::from_slice(b"\x00\x00\x00\x00PV-Msg03");
    let cipher3 = cipher
        .encrypt(nonce, inner.as_slice())
        .map_err(|e| Error(format!("pair-verify encrypt: {e}")))?;
    let m3 = encode_tlv8(&[(6, vec![3]), (5, cipher3)]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&m3);
    rp_send_plain(
        stream,
        json!({"event": {"_0": {"pairingData": {"_0": {
            "data": b64, "kind": "verifyManualPairing", "startNewSession": false
        }}}}}),
        2,
    )
    .await?;

    let res_m4 = rp_recv_env(stream).await?;
    let d4_b64 = res_m4["event"]["_0"]["pairingData"]["_0"]["data"]
        .as_str()
        .ok_or_else(|| Error("Pair-Verify 响应缺少 pairingData".into()))?;
    let d4 = base64::engine::general_purpose::STANDARD
        .decode(d4_b64)
        .map_err(|e| Error(e.to_string()))?;
    let m4 = decode_tlv8(&d4);
    if m4.get(&6).map(|v| v.as_slice()) != Some(&[4u8][..]) {
        crate::bail!("Pair-Verify failed! 设备配对校验未通过");
    }

    let mut client_key = [0u8; 32];
    let mut server_key = [0u8; 32];
    hkdf_sha512(shared_bytes, None, b"ClientEncrypt-main", &mut client_key)?;
    hkdf_sha512(shared_bytes, None, b"ServerEncrypt-main", &mut server_key)?;
    Ok(VerifyResult {
        psk: shared_bytes.to_vec(),
        client_key,
        server_key,
    })
}

pub async fn create_listener(
    stream: &mut TcpStream,
    vr: &VerifyResult,
) -> Result<u16> {
    let pid = std::process::id();
    let req = json!({"request": {"_0": {"createListener": {
        "key": base64::engine::general_purpose::STANDARD.encode(&vr.psk),
        "transportProtocolType": "tcp",
        "peerConnectionsInfo": [{"owningPID": pid, "owningProcessName": "CoreDeviceService"}]
    }}}});
    let nonce_bytes = [0u8; 12];
    let cipher = ChaCha20Poly1305::new_from_slice(&vr.client_key)
        .map_err(|e| Error(e.to_string()))?
        .encrypt(Nonce::from_slice(&nonce_bytes), serde_json::to_vec(&req)?.as_slice())
        .map_err(|e| Error(format!("createListener encrypt: {e}")))?;
    let env = json!({
        "message": {"streamEncrypted": {"_0": base64::engine::general_purpose::STANDARD.encode(&cipher)}},
        "originatedBy": "host",
        "sequenceNumber": 3
    });
    rp_send_env(stream, &env).await?;

    // 这里读到 EOF，就是配对记录已被设备吊销（stale pairing）。
    let res_env = rp_recv_env(stream).await?;
    let enc = res_env["message"]["streamEncrypted"]["_0"]
        .as_str()
        .ok_or_else(|| Error("createListener 响应缺少 streamEncrypted".into()))?;
    let enc_data = base64::engine::general_purpose::STANDARD
        .decode(enc)
        .map_err(|e| Error(e.to_string()))?;
    let plain = ChaCha20Poly1305::new_from_slice(&vr.server_key)
        .map_err(|e| Error(e.to_string()))?
        .decrypt(Nonce::from_slice(&nonce_bytes), enc_data.as_slice())
        .map_err(|e| Error(format!("createListener decrypt: {e}")))?;
    let res_obj: Value = serde_json::from_slice(&plain)?;
    let port = res_obj["response"]["_1"]["createListener"]["port"]
        .as_u64()
        .ok_or_else(|| Error(format!("createListener 响应缺少 port: {res_obj}")))?;
    Ok(port as u16)
}

/// TCP connect + pair-verify + createListener，返回 (psk, listener_port)。
pub async fn pair_verify_and_listen(
    host: &str,
    ctl_port: u16,
    record: &PairingRecord,
    connect_timeout: std::time::Duration,
    handshake_timeout: std::time::Duration,
) -> Result<(Vec<u8>, u16)> {
    let stream = tokio::time::timeout(connect_timeout, TcpStream::connect((host, ctl_port)))
        .await
        .map_err(|_| Error("timeout: connect to control port".into()))?
        .map_err(|e| Error(e.to_string()))?;
    let _ = stream.set_nodelay(true);
    let mut stream = stream;
    let vr = tokio::time::timeout(handshake_timeout, do_pair_verify(&mut stream, record))
        .await
        .map_err(|_| Error("timeout: pair-verify".into()))??;
    let port = tokio::time::timeout(handshake_timeout, create_listener(&mut stream, &vr))
        .await
        .map_err(|_| Error("timeout: createListener".into()))??;
    Ok((vr.psk, port))
}

/// RSD 端口指纹：发 RPPairing 握手第一帧，只接受回 RPPairing 魔数。
pub async fn rsd_fingerprint(host: &str, port: u16, timeout: std::time::Duration) -> bool {
    let fut = async {
        let mut s = TcpStream::connect((host, port)).await?;
        let body = serde_json::to_vec(&json!({
            "message": {"plain": {"_0": {"request": {"_0": {"handshake": {"_0": {
                "hostOptions": {"attemptPairVerify": true},
                "wireProtocolVersion": 19
            }}}}}}},
            "originatedBy": "host",
            "sequenceNumber": 0
        }))?;
        let mut buf = Vec::with_capacity(11 + body.len());
        buf.extend_from_slice(b"RPPairing");
        buf.extend_from_slice(&(body.len() as u16).to_be_bytes());
        buf.extend_from_slice(&body);
        s.write_all(&buf).await?;
        let mut magic = [0u8; 9];
        s.read_exact(&mut magic).await?;
        Ok::<bool, Error>(&magic == b"RPPairing")
    };
    tokio::time::timeout(timeout, fut).await.ok().and_then(|r| r.ok()).unwrap_or(false)
}