//! CoreDeviceSession equivalent: pairing → pair-verify → TLS-PSK → CDTunnel → userspace TCP → RSD.

use std::net::SocketAddrV6;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::error::{Error, Result};
use crate::lock::SessionLock;
use crate::net::{NetConfig, NetStack, TcpConn};
use crate::pairing::{self, PairingRecord};
use crate::remotexpc::RemoteXpc;
use crate::service::ServiceConn;
use crate::tls;
use crate::tunnel;
use crate::util::*;
use crate::xpc::{XpcValue, FLAG_WANTING_REPLY};

pub struct Rsd {
    pub net: Arc<NetStack>,
    pub xpc: tokio::sync::Mutex<RemoteXpc>,
    pub peer_info: XpcValue,
    pub server_ip: std::net::Ipv6Addr,
    pub local_ip: std::net::Ipv6Addr,
    pub handshake_uuid: String,
}

pub struct Session {
    pub rsd: Rsd,
    pub record: PairingRecord,
    pub host: String,
    pub server_addr: String,
    pub server_rsd_port: u16,
    _lock: Option<SessionLock>,
    _pump: Option<tokio::task::JoinHandle<()>>,
}

pub(crate) fn read_port_cache(host: &str) -> Option<u16> {
    let path = env_str("CDTK_RSD_PORT_CACHE").unwrap_or_else(|| "/tmp/.cdtk_rsd_port.json".into());
    let raw = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if v.get("host").and_then(|h| h.as_str()) == Some(host) {
        v.get("port").and_then(|p| p.as_u64()).map(|p| p as u16)
    } else {
        None
    }
}

fn write_port_cache(host: &str, port: u16) {
    let path = env_str("CDTK_RSD_PORT_CACHE").unwrap_or_else(|| "/tmp/.cdtk_rsd_port.json".into());
    let tmp = format!("{path}.{}.tmp", std::process::id());
    let cache = serde_json::json!({"host": host, "port": port, "ts": now_unix()});
    if std::fs::write(&tmp, cache.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn parse_scan_range() -> (u32, u32) {
    let raw = env_str("CDTK_RSD_SCAN_RANGE").unwrap_or_else(|| "49152-65535".into());
    if let Some((lo, hi)) = raw.split_once('-') {
        if let (Ok(lo), Ok(hi)) = (lo.trim().parse::<u32>(), hi.trim().parse::<u32>()) {
            return (lo.min(65535), (hi + 1).min(65536));
        }
    }
    (49152, 65536)
}

fn scan_enabled() -> bool {
    !matches!(env_str("CDTK_RSD_SCAN").as_deref(), Some("0") | Some("false") | Some("off"))
}

pub(crate) fn is_stale_pairing_failure(err: &Error) -> bool {
    err.0.contains("stale-eof")
}

fn is_port_level_failure(err: &Error) -> bool {
    let text = &err.0;
    if text.starts_with("timeout:") || text.contains("timed out") {
        return false;
    }
    if is_stale_pairing_failure(err) {
        return false;
    }
    ["Refused", "ConnectionReset", "Connection reset", "Cannot connect", "unreachable", "Network is unreachable", "early eof"]
        .iter()
        .any(|k| text.contains(k))
}

pub(crate) async fn tcp_probe(host: &str, port: u16, timeout: Duration) -> bool {
    matches!(tokio::time::timeout(timeout, tokio::net::TcpStream::connect((host, port))).await, Ok(Ok(_)))
}

pub(crate) async fn scan_for_rsd_port(host: &str, skip: &[u16]) -> Option<u16> {
    let (lo, hi_ex) = parse_scan_range();
    let hi = hi_ex;
    let budget = env_f64("CDTK_SCAN_BUDGET", 60.0, Some(1.0), true);
    let deadline = if budget > 0.0 { Some(Instant::now() + Duration::from_secs_f64(budget)) } else { None };
    let probe_timeout = Duration::from_secs_f64(env_f64("CDTK_RSD_SCAN_TIMEOUT", 1.2, Some(0.1), false));
    let concurrency = env_int("CDTK_RSD_SCAN_CONCURRENCY", 128, Some(1), Some(1024)) as usize;
    let mut start = lo as u32;
    while start < hi {
        if let Some(d) = deadline {
            if Instant::now() > d {
                eprintln!(
                    "[cdtk] 端口扫描超过 {:.0}s 预算，停止（可用 CDTK_SCAN_BUDGET 调整或 CDTK_RSD_PORT 指定）",
                    budget
                );
                return None;
            }
        }
        if start > lo as u32 {
            eprintln!("[cdtk] 已扫描到端口 {start}…");
        }
        let end = (start + 512).min(hi);
        let mut found: Vec<u16> = Vec::new();
        // 分批并发 TCP 探活
        let mut next = start;
        let mut joinset = tokio::task::JoinSet::new();
        while next < end || !joinset.is_empty() {
            while next < end && joinset.len() < concurrency {
                let p = next as u16;
                next += 1;
                let host = host.to_string();
                joinset.spawn(async move { (p, tcp_probe(&host, p, probe_timeout).await) });
            }
            if let Some(Ok((p, ok))) = joinset.join_next().await {
                if ok {
                    found.push(p);
                }
            }
        }
        found.sort_unstable();
        for p in found {
            if skip.contains(&p) {
                continue;
            }
            if pairing::rsd_fingerprint(host, p, Duration::from_millis(1500)).await {
                return Some(p);
            }
        }
        start = end;
    }
    None
}

impl Session {
    pub async fn connect(pairing_file: Option<&str>) -> Result<Session> {
        let lock = if std::env::var("CDTK_NO_LOCK").as_deref() == Ok("1") {
            None
        } else {
            Some(SessionLock::acquire().await?)
        };
        match Self::connect_inner(pairing_file, lock).await {
            Ok(s) => Ok(s),
            Err(e) => Err(e),
        }
    }

    async fn connect_inner(pairing_file: Option<&str>, lock: Option<SessionLock>) -> Result<Session> {
        let record = pairing::load_pairing(pairing_file)?;
        let host = env_str("CDTK_RSD_HOST").unwrap_or_else(|| "10.7.0.1".into());
        let port_explicit = env_str("CDTK_RSD_PORT").is_some();
        let preferred = env_int("CDTK_RSD_PORT", 49152, Some(1), Some(65535)) as u16;
        let handshake_timeout = Duration::from_secs_f64(env_f64("CDTK_HANDSHAKE_TIMEOUT", 10.0, Some(0.1), false));

        let mut queue: Vec<(u16, &'static str)> = Vec::new();
        if port_explicit {
            queue.push((preferred, "env"));
        } else {
            if let Some(c) = read_port_cache(&host) {
                queue.push((c, "cache"));
            }
            if !queue.iter().any(|(p, _)| *p == preferred) {
                queue.push((preferred, "preferred"));
            }
        }

        let mut tried: Vec<u16> = Vec::new();
        let mut last_err: Option<Error> = None;
        let mut psk_listen: Option<(Vec<u8>, u16)> = None;
        let mut scan_done = false;
        loop {
            let Some((ctl_port, _source)) = queue.first().copied() else {
                if !scan_done {
                    scan_done = true;
                    if let Some(e) = &last_err {
                        if scan_enabled() && !port_explicit && is_port_level_failure(e) {
                            eprintln!(
                                "[cdtk] 控制端口 {} 无 RSD 响应（{}），扫描 {}-{} 定位 remoted listener…",
                                tried.last().copied().unwrap_or(preferred),
                                short_err(e),
                                parse_scan_range().0,
                                parse_scan_range().1.saturating_sub(1)
                            );
                            if let Some(found) = scan_for_rsd_port(&host, &tried).await {
                                eprintln!("[cdtk] 发现 RSD 监听端口 {found}，已写入缓存");
                                queue.push((found, "scan"));
                                continue;
                            }
                        }
                    }
                }
                break;
            };
            queue.remove(0);
            if tried.contains(&ctl_port) {
                continue;
            }
            tried.push(ctl_port);
            match tokio::time::timeout(
                Duration::from_secs(5) + handshake_timeout * 2,
                pairing::pair_verify_and_listen(&host, ctl_port, &record, Duration::from_secs(5), handshake_timeout),
            )
            .await
            {
                Ok(Ok(res)) => {
                    psk_listen = Some(res);
                    break;
                }
                Ok(Err(e)) => {
                    last_err = Some(e);
                }
                Err(_) => {
                    last_err = Some(Error("timeout: handshake".into()));
                }
            }
        }

        let Some((psk, listener_port)) = psk_listen else {
            let last = last_err.unwrap_or_else(|| Error("未知错误".into()));
            if is_stale_pairing_failure(&last) {
                crate::bail!(
                    "配对记录已失效：设备接受了 Pair-Verify，但拒绝用它派生隧道密钥。\n  （现象：createListener 读到 0 字节即 EOF）\nPair-Verify 只校验 host 签名，查不出设备端还有没有这条 host 注册，\n所以握手阶段永远是通过的，只有真建隧道时才会暴露。\n常见起因：改过锁屏密码、恢复过系统、或在这台手机上重新配对过。\n  ① 重新导出一份配对记录（StikPair，或电脑上的 wloc）；\n  ② cp '<新导出>.plist' /root/.cdtk/pairing/pairingFile.plist\n     chmod 600 /root/.cdtk/pairing/pairingFile.plist\n  ③ 确认身份确实换了（identifier 是稳定 UUID，不是设备 UDID）；\n  ④ cdtk-doctor 第 6 步复查。\n注意：这不是回环问题，重插 USB 与重启手机都不会有用。"
                );
            }
            let tried_s = tried.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",");
            let tried_disp = if tried_s.is_empty() { preferred.to_string() } else { tried_s.clone() };
            crate::bail!(
                "无法连接到 CoreDevice RSD 本地回环 ({}:{}): {}\n连接握手失败，请逐项检查以下要点：\n  ① 代理软件本地回环：确认 Surge 已开启 10.7.0.1 = reflect 本地回环反射\n     (并配置 tun-included-routes = 10.7.0.1/32)；若自定义了端口，请同步设置\n     export CDTK_RSD_HOST=... / export CDTK_RSD_PORT=... 覆盖目标地址；\n  ② 系统【开发者模式】：确认【设置 ➡️ 隐私与安全性 ➡️ 开发者模式】已开启，\n     否则内核 remoted 守护进程不会监听 RSD 端口；\n  ③ 【iPhone 是否处于解锁亮屏状态】：锁屏会导致内核 RSD 端口被系统临时\n     挂起/挂断，连接失败。请解锁并保持屏幕常亮后重试！\n  ④ 已试端口: {}。若 49152-65535 范围内一个 RSD listener 都找不到，\n     说明 remoted 的 listener 已被关闭（双身份 re-attach / 锁屏挂起 /\n     长时间没有 paired-host 事件）。唯一可靠恢复是用数据线重插 USB\n     触发一次 paired-host 事件；重启手机无效。",
                host, tried_s, last, tried_disp
            );
        };
        let ctl_port = *tried.last().unwrap_or(&preferred);
        write_port_cache(&host, ctl_port);

        // TLS-PSK → CDTunnel
        let mut stream = tls::connect_psk(&host, listener_port, &psk).await?;
        let hs = tunnel::tunnel_handshake(&mut stream).await?;
        let server_addr = hs.server_address.clone();
        let server_ip: std::net::Ipv6Addr = server_addr
            .parse()
            .map_err(|_| Error(format!("无效的 serverAddress: {server_addr}")))?;
        let client_addr = hs.client_parameters.address.clone();
        let local_ip: std::net::Ipv6Addr = client_addr
            .parse()
            .map_err(|_| Error(format!("无效的隧道本地地址: {client_addr}")))?;
        let mtu = hs.client_parameters.mtu.unwrap_or(16000);

        let (net, in_tx, out_rx) = NetStack::spawn(NetConfig {
            local_addr: client_addr.clone(),
            mtu,
            server_addr: server_addr.clone(),
        })?;
        let net = Arc::new(net);
        let pump = tunnel::spawn_tunnel_pump(stream, in_tx, out_rx);

        let uuid = pairing::host_handshake_uuid(&record);
        if std::env::var("CDTK_DEBUG").as_deref() == Ok("1") {
            eprintln!("[cdtk] RSD handshake uuid = {uuid}（与 pair-verify 身份一致）");
        }

        let remote = SocketAddrV6::new(server_ip, hs.server_rsd_port, 0, 0);
        let conn = net.connect(remote).await?;
        let mut xpc = RemoteXpc::connect(conn).await?;

        // send_device_handshake
        let uuid_bytes = uuid::Uuid::parse_str(&uuid)
            .map_err(|_| Error(format!("无法把握手 UUID 解析为 UUID: {uuid}")))?;
        let mut h = XpcValue::dict();
        h.insert("MessageType", XpcValue::String("Handshake".into()));
        h.insert("MessagingProtocolVersion", XpcValue::UInt64(7));
        h.insert("UUID", XpcValue::Uuid(*uuid_bytes.as_bytes()));
        let mut props = XpcValue::dict();
        props.insert("RemoteXPCVersionFlags", XpcValue::UInt64(0x0100_0000_0000_0006));
        props.insert("SensitivePropertiesVisible", XpcValue::Bool(true));
        h.insert("Properties", props);
        h.insert("Services", XpcValue::dict());
        xpc.send_request(&h, false).await?;
        let peer_info = tokio::time::timeout(Duration::from_secs(10), xpc.receive_response())
            .await
            .map_err(|_| Error("等待 RSD peer_info 超时".into()))??;

        let rsd = Rsd {
            net,
            xpc: tokio::sync::Mutex::new(xpc),
            peer_info,
            server_ip,
            local_ip,
            handshake_uuid: uuid,
        };
        Ok(Session {
            rsd,
            record,
            host,
            server_addr,
            server_rsd_port: hs.server_rsd_port,
            _lock: lock,
            _pump: Some(pump),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(p) = self._pump.take() {
            p.abort();
        }
    }
}

fn short_err(e: &Error) -> String {
    let s = e.0.lines().next().unwrap_or("");
    s.chars().take(80).collect()
}

impl Rsd {
    pub fn udid(&self) -> String {
        self.peer_info
            .get("Properties")
            .and_then(|p| p.get("UniqueDeviceID"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    }

    pub fn product_type(&self) -> String {
        self.peer_info
            .get("Properties")
            .and_then(|p| p.get("ProductType"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    }

    pub fn product_version(&self) -> String {
        self.peer_info
            .get("Properties")
            .and_then(|p| p.get("OSVersion"))
            .and_then(|v| v.as_str())
            .unwrap_or("1.0")
            .to_string()
    }

    pub fn product_build_version(&self) -> String {
        self.peer_info
            .get("Properties")
            .and_then(|p| p.get("BuildVersion"))
            .and_then(|v| v.as_str())
            .unwrap_or("未知")
            .to_string()
    }

    pub fn service_entry(&self, name: &str) -> Option<&XpcValue> {
        self.peer_info.get("Services").and_then(|s| s.get(name))
    }

    pub fn get_service_port(&self, name: &str) -> Result<u16> {
        let entry = self
            .service_entry(name)
            .ok_or_else(|| Error(format!("设备不提供该服务: {name}")))?;
        let port = entry
            .get("Port")
            .and_then(|p| p.as_u64())
            .or_else(|| entry.get("Port").and_then(|p| p.as_str()).and_then(|s| s.parse().ok()))
            .ok_or_else(|| Error(format!("服务 {name} 的 peer_info 缺少 Port")))?;
        Ok(port as u16)
    }

    pub fn service_features(&self, name: &str) -> Vec<String> {
        self.service_entry(name)
            .and_then(|e| e.get("Properties"))
            .and_then(|p| p.get("Features"))
            .and_then(|f| f.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default()
    }

    pub fn require_feature(&self, service: &str, feature: &str) -> Result<()> {
        let feats = self.service_features(service);
        if !feats.is_empty() && !feats.iter().any(|f| f == feature) {
            return Err(Error(format!("服务 {service} 未声明特性 {feature}")));
        }
        Ok(())
    }

    pub async fn connect_tcp(&self, port: u16) -> Result<TcpConn> {
        let remote = SocketAddrV6::new(self.server_ip, port, 0, 0);
        self.net.connect(remote).await
    }

    /// Opens a lockdown-style (RSDCheckin) service.
    pub async fn start_lockdown_service(&self, name: &str) -> Result<ServiceConn> {
        let port = self.get_service_port(name)?;
        let conn = self.connect_tcp(port).await?;
        let mut svc = ServiceConn::new(conn);
        let mut checkin = plist::Dictionary::new();
        checkin.insert("Label".into(), plist::Value::String("pymobiledevice3".into()));
        checkin.insert("ProtocolVersion".into(), plist::Value::String("2".into()));
        checkin.insert("Request".into(), plist::Value::String("RSDCheckin".into()));
        let resp = svc.send_recv_plist(&plist::Value::Dictionary(checkin)).await?;
        let rd = resp
            .as_dictionary()
            .ok_or_else(|| Error("RSDCheckin 响应不是字典".into()))?;
        if pstr(rd, "Request").as_deref() != Some("RSDCheckin") {
            return Err(Error(format!("服务 {name} 的 checkin 响应异常: {resp:?}")));
        }
        let resp2 = svc.recv_plist().await?;
        let rd2 = resp2.as_dictionary().ok_or_else(|| Error("StartService 响应不是字典".into()))?;
        if pstr(rd2, "Request").as_deref() != Some("StartService") {
            return Err(Error(format!("服务 {name} 的 StartService 响应异常: {resp2:?}")));
        }
        if let Some(err) = pstr(rd2, "Error") {
            return Err(Error(format!("启动服务 {name} 失败: {err}")));
        }
        Ok(svc)
    }

    /// Opens a RemoteXPC (HTTP/2) service connection.
    pub async fn start_remote_service(&self, name: &str) -> Result<RemoteXpc> {
        let port = self.get_service_port(name)?;
        let conn = self.connect_tcp(port).await?;
        RemoteXpc::connect(conn).await
    }
}

/// CoreDevice generic request envelope.
pub fn core_device_request(feature: Option<&str>, input: XpcValue, action: Option<&str>) -> XpcValue {
    let mut version = XpcValue::dict();
    version.insert(
        "components",
        XpcValue::Array(vec![
            XpcValue::UInt64(629),
            XpcValue::UInt64(3),
        ]),
    );
    version.insert("originalComponentsCount", XpcValue::Int64(2));
    version.insert("stringValue", XpcValue::String("629.3".into()));

    let mut req = XpcValue::dict();
    req.insert("CoreDevice.CoreDeviceDDIProtocolVersion", XpcValue::Int64(2));
    req.insert("CoreDevice.coreDeviceVersion", version);
    req.insert("CoreDevice.deviceIdentifier", XpcValue::String(uuid::Uuid::new_v4().to_string()));
    req.insert("CoreDevice.input", input);
    req.insert("CoreDevice.invocationIdentifier", XpcValue::String(uuid::Uuid::new_v4().to_string()));
    if let Some(f) = feature {
        req.insert("CoreDevice.featureIdentifier", XpcValue::String(f.into()));
        req.insert("CoreDevice.action", XpcValue::dict());
    }
    if let Some(a) = action {
        req.insert("CoreDevice.actionIdentifier", XpcValue::String(a.into()));
    }
    req
}

pub async fn core_device_invoke(
    xpc: &mut RemoteXpc,
    feature: Option<&str>,
    input: XpcValue,
    action: Option<&str>,
) -> Result<XpcValue> {
    let req = core_device_request(feature, input, action);
    let resp = xpc.send_receive_request(&req).await?;
    match resp.get("CoreDevice.output") {
        Some(out) => Ok(out.clone()),
        None => {
            let detail = resp
                .get("CoreDevice.error")
                .and_then(|e| e.get("userInfo"))
                .and_then(|u| u.get("NSLocalizedDescription"))
                .and_then(|d| d.as_str())
                .map(|s| s.to_string());
            match detail {
                Some(d) => Err(Error(format!("CoreDevice 调用 {} 失败: {d}", feature.unwrap_or("?")))),
                None => Err(Error(format!("CoreDevice 调用 {} 失败: {}", feature.unwrap_or("?"), resp.to_json()))),
            }
        }
    }
}

pub fn _keep_flag(_: u32) -> u32 {
    FLAG_WANTING_REPLY
}

pub fn _keep_mpsc(_: mpsc::Sender<u8>) {}