//! Lockdown (plist) services over RSD shims: MobileConfig, SpringBoardServices, Diagnostics.

use crate::error::{Error, Result};
use crate::rsd::Rsd;
use crate::service::ServiceConn;
use crate::util::*;

pub const MC_RSD_SERVICE: &str = "com.apple.mobile.MCInstall.shim.remote";
pub const SB_RSD_SERVICE: &str = "com.apple.springboardservices.shim.remote";
pub const DIAG_RSD_SERVICE: &str = "com.apple.mobile.diagnostics_relay.shim.remote";
pub const SYSLOG_RSD_SERVICE: &str = "com.apple.syslog_relay.shim.remote";
pub const CRASH_COPY_RSD_SERVICE: &str = "com.apple.crashreportcopymobile.shim.remote";
pub const CRASH_MOVER_RSD_SERVICE: &str = "com.apple.crashreportmover.shim.remote";

fn d_from(pairs: &[(&str, plist::Value)]) -> plist::Value {
    let mut d = plist::Dictionary::new();
    for (k, v) in pairs {
        d.insert((*k).into(), v.clone());
    }
    plist::Value::Dictionary(d)
}

// ── MobileConfig ─────────────────────────────────────────────────────────────

pub async fn mc_request(svc: &mut ServiceConn, request: plist::Dictionary) -> Result<plist::Dictionary> {
    let resp = svc.send_recv_plist(&plist::Value::Dictionary(request)).await?;
    let Some(d) = resp.as_dictionary() else {
        return Err(Error("MCInstall 响应不是字典".into()));
    };
    if pstr(d, "Status").as_deref() != Some("Acknowledged") {
        let mut msg = format!("设备拒绝了描述文件请求: Status={:?}", pstr(d, "Status"));
        if let Some(plist::Value::Array(chain)) = d.get("ErrorChain") {
            let parts: Vec<String> = chain
                .iter()
                .filter_map(|e| e.as_dictionary())
                .map(|e| {
                    format!(
                        "{}({}): {}",
                        pstr(e, "ErrorDomain").unwrap_or_default(),
                        pint(e, "ErrorCode").unwrap_or(-1),
                        pstr(e, "LocalizedDescription").unwrap_or_default()
                    )
                })
                .collect();
            if !parts.is_empty() {
                msg = format!("{msg}; {}", parts.join("; "));
            }
        }
        return Err(Error(msg));
    }
    Ok(d.clone())
}

pub async fn mc_connect(rsd: &Rsd) -> Result<ServiceConn> {
    rsd.start_lockdown_service(MC_RSD_SERVICE).await
}

pub async fn mc_get_profile_list(svc: &mut ServiceConn) -> Result<plist::Dictionary> {
    let mut req = plist::Dictionary::new();
    req.insert("RequestType".into(), plist::Value::String("GetProfileList".into()));
    let resp = mc_request(svc, req).await?;
    let mut out = plist::Dictionary::new();
    if let Some(plist::Value::Dictionary(m)) = resp.get("ProfileMetadata") {
        out = m.clone();
    }
    Ok(out)
}

pub async fn mc_install_profile(svc: &mut ServiceConn, payload: &[u8]) -> Result<()> {
    let mut req = plist::Dictionary::new();
    req.insert("RequestType".into(), plist::Value::String("InstallProfile".into()));
    req.insert("Payload".into(), plist::Value::Data(payload.to_vec()));
    let _ = mc_request(svc, req).await?;
    Ok(())
}

pub async fn mc_install_profile_silent(svc: &mut ServiceConn, payload: &[u8]) -> Result<()> {
    let mut req = plist::Dictionary::new();
    req.insert("RequestType".into(), plist::Value::String("InstallProfileSilent".into()));
    req.insert("Payload".into(), plist::Value::Data(payload.to_vec()));
    let _ = mc_request(svc, req).await?;
    Ok(())
}

/// 监管身份静默安装：Escalate → EscalateResponse(PKCS7) → ProceedWithKeybagMigration → InstallProfileSilent。
pub async fn mc_install_profile_supervised(svc: &mut ServiceConn, keybag_pem: &[u8], payload: &[u8]) -> Result<()> {
    use openssl::pkcs7::{Pkcs7, Pkcs7Flags};
    use openssl::pkey::PKey;
    use openssl::x509::X509;
    let cert = X509::from_pem(keybag_pem).map_err(|e| Error(format!("keybag 证书解析失败: {e}")))?;
    let pkey: PKey<openssl::pkey::Private> =
        PKey::private_key_from_pem(keybag_pem).map_err(|e| Error(format!("keybag 私钥解析失败: {e}")))?;
    let cert_der = cert.to_der()?;

    let mut req = plist::Dictionary::new();
    req.insert("RequestType".into(), plist::Value::String("Escalate".into()));
    req.insert("SupervisorCertificate".into(), plist::Value::Data(cert_der));
    let resp = mc_request(svc, req).await?;
    let challenge = pdata(&resp, "Challenge").ok_or_else(|| Error("Escalate 响应缺少 Challenge".into()))?;

    let flags = Pkcs7Flags::BINARY | Pkcs7Flags::NOATTR;
    let stack = openssl::stack::Stack::new()?;
    let signed = Pkcs7::sign(&cert, &pkey, &stack, &challenge, flags)
        .or_else(|_| {
            let stack = openssl::stack::Stack::new()?;
            Pkcs7::sign(&cert, &pkey, &stack, &challenge, Pkcs7Flags::BINARY)
        })
        .map_err(|e| Error(format!("PKCS7 签名失败: {e}")))?;
    let signed_der = signed.to_der()?;

    let mut req2 = plist::Dictionary::new();
    req2.insert("RequestType".into(), plist::Value::String("EscalateResponse".into()));
    req2.insert("SignedRequest".into(), plist::Value::Data(signed_der));
    let _ = mc_request(svc, req2).await?;

    let mut req3 = plist::Dictionary::new();
    req3.insert("RequestType".into(), plist::Value::String("ProceedWithKeybagMigration".into()));
    let _ = mc_request(svc, req3).await?;

    mc_install_profile_silent(svc, payload).await
}

pub async fn mc_remove_profile(svc: &mut ServiceConn, identifier: &str) -> Result<()> {
    let meta = mc_get_profile_list(svc).await?;
    let Some(plist::Value::Dictionary(m)) = meta.get(identifier) else {
        return Ok(());
    };
    let mut inner = plist::Dictionary::new();
    inner.insert("PayloadType".into(), plist::Value::String("Configuration".into()));
    inner.insert("PayloadIdentifier".into(), plist::Value::String(identifier.into()));
    inner.insert("PayloadUUID".into(), m.get("PayloadUUID").cloned().unwrap_or(plist::Value::String(String::new())));
    inner.insert("PayloadVersion".into(), m.get("PayloadVersion").cloned().unwrap_or(plist::Value::Integer(1.into())));
    let data = plist_to_binary(&plist::Value::Dictionary(inner))?;

    let mut req = plist::Dictionary::new();
    req.insert("RequestType".into(), plist::Value::String("RemoveProfile".into()));
    req.insert("ProfileIdentifier".into(), plist::Value::Data(data));
    let _ = mc_request(svc, req).await?;
    Ok(())
}

// ── SpringBoardServices ─────────────────────────────────────────────────────

pub async fn sb_connect(rsd: &Rsd) -> Result<ServiceConn> {
    rsd.start_lockdown_service(SB_RSD_SERVICE).await
}

pub async fn sb_get_icon_state(svc: &mut ServiceConn, format_version: Option<&str>) -> Result<plist::Value> {
    let mut req = plist::Dictionary::new();
    req.insert("command".into(), plist::Value::String("getIconState".into()));
    if let Some(fv) = format_version {
        req.insert("formatVersion".into(), plist::Value::String(fv.into()));
    }
    svc.send_recv_plist(&plist::Value::Dictionary(req)).await
}

pub async fn sb_set_icon_state(svc: &mut ServiceConn, state: &plist::Value) -> Result<()> {
    let mut d = plist::Dictionary::new();
    d.insert("command".into(), plist::Value::String("setIconState".into()));
    d.insert("iconState".into(), state.clone());
    let raw = plist_to_xml(&plist::Value::Dictionary(d))?;
    svc.send_prefixed(&raw).await
}

// ── Diagnostics ─────────────────────────────────────────────────────────────

pub async fn diag_action(svc: &mut ServiceConn, request: plist::Dictionary) -> Result<plist::Dictionary> {
    let resp = svc.send_recv_plist(&plist::Value::Dictionary(request)).await?;
    let Some(d) = resp.as_dictionary() else { return Err(Error("diagnostics 响应不是字典".into())) };
    if let Some(st) = pstr(d, "Status") {
        if st != "Success" {
            return Err(Error(format!("diagnostics 请求失败: Status={st}")));
        }
    }
    Ok(d.clone())
}

pub async fn diag_ioregistry(svc: &mut ServiceConn, ioclass: Option<&str>, name: Option<&str>, plane: Option<&str>) -> Result<plist::Value> {
    let mut req = plist::Dictionary::new();
    if let Some(v) = plane {
        req.insert("CurrentPlane".into(), plist::Value::String(v.into()));
    }
    if let Some(v) = name {
        req.insert("EntryName".into(), plist::Value::String(v.into()));
    }
    if let Some(v) = ioclass {
        req.insert("EntryClass".into(), plist::Value::String(v.into()));
    }
    req.insert("Request".into(), plist::Value::String("IORegistry".into()));
    let resp = diag_action(svc, req).await?;
    let out = resp
        .get("Diagnostics")
        .and_then(|d| d.as_dictionary())
        .and_then(|d| d.get("IORegistry"))
        .cloned()
        .unwrap_or(plist::Value::Dictionary(plist::Dictionary::new()));
    Ok(out)
}

pub async fn diag_get_battery(svc: &mut ServiceConn) -> Result<plist::Value> {
    diag_ioregistry(svc, Some("IOPMPowerSource"), None, None).await
}

/// decode vis(3) escaping used by syslog_relay.
pub fn decode_vis(line: &[u8]) -> Vec<u8> {
    if !line.contains(&b'\\') {
        return line.to_vec();
    }
    let mut out = Vec::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        if line[i] != b'\\' {
            out.push(line[i]);
            i += 1;
            continue;
        }
        // \M-x / \M^X
        if i + 3 < line.len() && line[i + 1] == b'M' && line[i + 2] == b'-' && (0x21..=0x7e).contains(&line[i + 3]) {
            out.push(line[i + 3] | 0x80);
            i += 4;
            continue;
        }
        if i + 3 < line.len() && line[i + 1] == b'M' && line[i + 2] == b'^' && (b'@'..=b'_').contains(&line[i + 3]) {
            out.push((line[i + 3] ^ 0x40) | 0x80);
            i += 4;
            continue;
        }
        if i + 3 < line.len() && (b'0'..=b'7').contains(&line[i + 1]) && (b'0'..=b'7').contains(&line[i + 2]) && (b'0'..=b'7').contains(&line[i + 3]) {
            let v = ((line[i + 1] - b'0') as u32 * 64 + (line[i + 2] - b'0') as u32 * 8 + (line[i + 3] - b'0') as u32) as u8;
            if (0x80..=0xff).contains(&v) || (0x20..0x7f).contains(&v) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        if i + 1 < line.len() && line[i + 1] == b'\\' {
            out.push(b'\\');
            i += 2;
            continue;
        }
        out.push(line[i]);
        i += 1;
    }
    out
}

/// 防误用：读取已安装描述文件的显示名等。
pub fn profile_payload_name(data: &[u8]) -> String {
    if let Ok(pl) = plist_from_bytes(data) {
        if let Some(d) = pl.as_dictionary() {
            if let Some(v) = d.get("PayloadDisplayName").and_then(|v| v.as_string()) {
                return v.to_string();
            }
            if let Some(v) = d.get("PayloadIdentifier").and_then(|v| v.as_string()) {
                return v.to_string();
            }
        }
    }
    String::new()
}

pub fn _unused() -> plist::Value {
    d_from(&[])
}