use base64::Engine;
use serde_json::Value as Json;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};

pub fn env_str(name: &str) -> Option<String> {
    match env::var(name) {
        Ok(v) if !v.trim().is_empty() => Some(v),
        _ => None,
    }
}

pub fn env_f64(name: &str, default: f64, lo: Option<f64>, zero_unlimited: bool) -> f64 {
    let Some(raw) = env_str(name) else { return default };
    match raw.trim().parse::<f64>() {
        Ok(v) => {
            if zero_unlimited && v == 0.0 {
                return 0.0;
            }
            if let Some(lo) = lo {
                if v < lo {
                    eprintln!("[cdtk] {name}={raw:?} 小于下限 {lo}，按 {lo} 处理");
                    return lo;
                }
            }
            v
        }
        Err(_) => {
            eprintln!("[cdtk] {name}={raw:?} 不是数字，按默认 {default} 处理");
            default
        }
    }
}

pub fn env_int(name: &str, default: i64, lo: Option<i64>, hi: Option<i64>) -> i64 {
    let Some(raw) = env_str(name) else { return default };
    match raw.trim().parse::<i64>() {
        Ok(v) => {
            if let Some(lo) = lo {
                if v < lo {
                    eprintln!("[cdtk] {name}={raw:?} 小于下限 {lo}，按默认 {default} 处理");
                    return default;
                }
            }
            if let Some(hi) = hi {
                if v > hi {
                    eprintln!("[cdtk] {name}={raw:?} 大于上限 {hi}，按默认 {default} 处理");
                    return default;
                }
            }
            v
        }
        Err(_) => {
            eprintln!("[cdtk] {name}={raw:?} 不是整数，按默认 {default} 处理");
            default
        }
    }
}

pub fn hex_encode(d: &[u8]) -> String {
    let mut s = String::with_capacity(d.len() * 2);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.is_empty() || s.len() % 2 != 0 {
        return None;
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    for i in (0..b.len()).step_by(2) {
        let hi = (b[i] as char).to_digit(16)?;
        let lo = (b[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

pub fn b64_encode(d: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(d)
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(s.as_bytes())
        .map_err(|e| Error(format!("base64: {e}")))
}

pub fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn now_unix_i64() -> i64 {
    now_unix() as i64
}

/// 本地时间字符串 `YYYY-MM-DD HH:MM:SS`（用于日志/崩溃时间展示）。
pub fn fmt_time(unix: f64) -> String {
    if !unix.is_finite() {
        return "未知时间".into();
    }
    let secs = unix as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&secs, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

// ── plist helpers ────────────────────────────────────────────────────────────

pub fn plist_from_bytes(data: &[u8]) -> Result<plist::Value> {
    plist::Value::from_reader(std::io::Cursor::new(data)).map_err(Error::from)
}

pub fn plist_to_xml(v: &plist::Value) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    v.to_writer_xml(&mut out)?;
    Ok(out)
}

pub fn plist_to_binary(v: &plist::Value) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out)?;
    Ok(out)
}

pub fn plist_to_json(v: &plist::Value) -> Json {
    match v {
        plist::Value::Dictionary(d) => {
            let mut m = serde_json::Map::new();
            for (k, val) in d {
                m.insert(k.clone(), plist_to_json(val));
            }
            Json::Object(m)
        }
        plist::Value::Array(a) => Json::Array(a.iter().map(plist_to_json).collect()),
        plist::Value::String(s) => Json::String(s.clone()),
        plist::Value::Integer(i) => {
            if let Some(v) = i.as_signed() {
                Json::Number(v.into())
            } else if let Some(v) = i.as_unsigned() {
                Json::Number(v.into())
            } else {
                Json::Null
            }
        }
        plist::Value::Real(f) => Json::Number(serde_json::Number::from_f64(*f).unwrap_or_else(|| 0.into())),
        plist::Value::Boolean(b) => Json::Bool(*b),
        plist::Value::Date(d) => Json::String(d.to_xml_format()),
        plist::Value::Data(d) => Json::String(b64_encode(d)),
        plist::Value::Uid(u) => Json::String(format!("{u:?}")),
        _ => Json::Null,
    }
}

pub fn json_to_plist(v: &Json) -> plist::Value {
    match v {
        Json::Object(m) => {
            let mut d = plist::Dictionary::new();
            for (k, val) in m {
                d.insert(k.clone(), json_to_plist(val));
            }
            plist::Value::Dictionary(d)
        }
        Json::Array(a) => plist::Value::Array(a.iter().map(json_to_plist).collect()),
        Json::String(s) => plist::Value::String(s.clone()),
        Json::Bool(b) => plist::Value::Boolean(*b),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                plist::Value::Integer(i.into())
            } else if let Some(u) = n.as_u64() {
                plist::Value::Integer(u.into())
            } else {
                plist::Value::Real(n.as_f64().unwrap_or(0.0))
            }
        }
        Json::Null => plist::Value::String(String::new()),
    }
}

pub fn pdict_get<'a>(d: &'a plist::Dictionary, k: &str) -> Option<&'a plist::Value> {
    d.get(k)
}

pub fn pstr(d: &plist::Dictionary, k: &str) -> Option<String> {
    match d.get(k) {
        Some(plist::Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

pub fn pbool(d: &plist::Dictionary, k: &str) -> Option<bool> {
    match d.get(k) {
        Some(plist::Value::Boolean(b)) => Some(*b),
        Some(plist::Value::Integer(i)) => i.as_signed().map(|x| x != 0),
        _ => None,
    }
}

pub fn pint(d: &plist::Dictionary, k: &str) -> Option<i64> {
    match d.get(k) {
        Some(plist::Value::Integer(i)) => i.as_signed().or_else(|| i.as_unsigned().map(|u| u as i64)),
        Some(plist::Value::Real(f)) => Some(*f as i64),
        Some(plist::Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

pub fn pdata(d: &plist::Dictionary, k: &str) -> Option<Vec<u8>> {
    match d.get(k) {
        Some(plist::Value::Data(b)) => Some(b.clone()),
        _ => None,
    }
}

pub fn pkey_to_string(k: &plist::Value, fallback: &str) -> String {
    match k {
        plist::Value::String(s) => s.clone(),
        plist::Value::Integer(i) => i
            .as_signed()
            .map(|v| v.to_string())
            .or_else(|| i.as_unsigned().map(|v| v.to_string()))
            .unwrap_or_else(|| fallback.to_string()),
        plist::Value::Uid(u) => format!("{u:?}"),
        _ => fallback.to_string(),
    }
}

pub fn ensure_dir(p: &Path) -> Result<()> {
    fs::create_dir_all(p)?;
    Ok(())
}

pub fn expand_home(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(p)
}

/// rcodesign 的 PEM 导出：把 p12 解成 "私钥 PKCS8 PEM + 证书 PEM"。
pub fn export_p12_pem(p12_path: &str, pwd: &str, out_path: &str) -> Result<()> {
    use openssl::pkcs12::Pkcs12;
    use openssl::pkey::PKey;
    let raw = fs::read(p12_path)?;
    let mut cands = vec![pwd.to_string()];
    for sep in ["：", ":"] {
        if let Some((_, rest)) = pwd.split_once(sep) {
            cands.push(rest.to_string());
        }
    }
    let mut last_err = String::new();
    for cand in cands {
        let parsed = match Pkcs12::from_der(&raw) {
            Ok(p) => p,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let (pkey, cert) = match parsed.parse2(&cand) {
            Ok(info) => (info.pkey, info.cert),
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let (Some(pkey), Some(cert)) = (pkey, cert) else {
            last_err = "P12 里没有私钥或证书".into();
            continue;
        };
        let pem_key = pkey.private_key_to_pem_pkcs8()?;
        let pem_cert = cert.to_pem()?;
        let mut out = pem_key;
        out.extend_from_slice(&pem_cert);
        if let Some(cas) = parsed.parse2(&cand).ok().and_then(|i| i.ca) {
            for c in cas {
                out.extend_from_slice(&c.to_pem()?);
            }
        }
        // keep PKey import used (ensures type checks)
        let _: &PKey<_> = &pkey;
        let mut f = fs::File::create(out_path)?;
        use std::io::Write;
        f.write_all(&out)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(out_path, fs::Permissions::from_mode(0o600));
        }
        return Ok(());
    }
    Err(Error(format!("P12 解密失败（密码或格式不对）: {last_err}")))
}