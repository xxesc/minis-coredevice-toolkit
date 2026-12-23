//! CoreDevice RemoteXPC 服务：AppService / DeviceInfo / DisplayService / UniversalHID。

use crate::error::{Error, Result};
use crate::remotexpc::RemoteXpc;
use crate::rsd::{core_device_invoke, Rsd};
use crate::xpc::{XpcValue, FLAG_WANTING_REPLY};
use crate::bail;

pub const SERVICE_APPSERVICE: &str = "com.apple.coredevice.appservice";
pub const SERVICE_DEVICEINFO: &str = "com.apple.coredevice.deviceinfo";
pub const SERVICE_DISPLAY: &str = "com.apple.coredevice.displayservice";
pub const SERVICE_HID: &str = "com.apple.coredevice.hid.universalhidservice";

pub const FEAT_LISTAPPS: &str = "com.apple.coredevice.feature.listapps";
pub const FEAT_STREAMAPPLIST: &str = "com.apple.coredevice.feature.streamapplist";
pub const FEAT_LAUNCHAPPLICATION: &str = "com.apple.coredevice.feature.launchapplication";
pub const FEAT_LISTPROCESSES: &str = "com.apple.coredevice.feature.listprocesses";
pub const FEAT_STREAMPROCESSLIST: &str = "com.apple.coredevice.feature.streamprocesslist";
pub const FEAT_GETDEVICEINFO: &str = "com.apple.coredevice.feature.getdeviceinfo";
pub const FEAT_GETDISPLAYINFO: &str = "com.apple.coredevice.feature.getdisplayinfo";
pub const FEAT_STARTMEDIASTREAM: &str = "com.apple.coredevice.feature.startmediastream";
pub const FEAT_STOPMEDIASTREAM: &str = "com.apple.coredevice.feature.stopmediastream";
pub const FEAT_UNIVERSALHID: &str = "com.apple.coredevice.feature.remote.universalhidservice";

pub const ACTION_MEDIASTREAM_START: &str = "com.apple.coredevice.action.mediastreamstart";
pub const ACTION_MEDIASTREAM_STOP: &str = "com.apple.coredevice.action.mediastreamstop";

pub const TOUCHSCREEN_STATE_CONTACT: u8 = 0xC2;
pub const TOUCHSCREEN_STATE_RELEASE: u8 = 0x02;
pub const HID_SURFACE_MAIN_TOUCHSCREEN: u64 = 257;
pub const TOUCH_AUTH_SETTLE_MS: u64 = 500;

/// 打开一个 CoreDevice RemoteXPC 服务通道。
pub async fn connect_service(rsd: &Rsd, service: &str) -> Result<RemoteXpc> {
    rsd.start_remote_service(service).await
}

/// 构造一个带 UUID 键的 Swift Codable 包装值。
fn uuid_wrap(u: uuid::Uuid) -> XpcValue {
    let mut d = XpcValue::dict();
    d.insert("uuid", XpcValue::Uuid(*u.as_bytes()));
    d
}

fn int_wrap(v: i64) -> XpcValue {
    let mut d = XpcValue::dict();
    d.insert("int", XpcValue::Int64(v));
    d
}

fn string_wrap(s: &str) -> XpcValue {
    let mut d = XpcValue::dict();
    d.insert("string", XpcValue::String(s.to_string()));
    d
}

// ---------------------------------------------------------------------------
// AppService
// ---------------------------------------------------------------------------

pub fn apps_request_params() -> XpcValue {
    let mut a = XpcValue::dict();
    a.insert("includeAppClips", XpcValue::Bool(true));
    a.insert("includeRemovableApps", XpcValue::Bool(true));
    a.insert("includeHiddenApps", XpcValue::Bool(true));
    a.insert("includeInternalApps", XpcValue::Bool(true));
    a.insert("includeDefaultApps", XpcValue::Bool(true));
    a.insert("requireContainerAccess", XpcValue::Bool(false));
    a.insert("includeAppGroupIdentifiers", XpcValue::Bool(false));
    a.insert("includeContainerPaths", XpcValue::Bool(false));
    a
}

/// 流式调用：发送一次请求，循环读取 side-channel 消息，逐个返回元素。
async fn stream_invoke(
    xpc: &mut RemoteXpc,
    feature: &str,
    input: XpcValue,
    action: Option<&str>,
) -> Result<Vec<XpcValue>> {
    let side = uuid::Uuid::new_v4();
    let mut inner = XpcValue::dict();
    inner.insert("actualInput", input);
    let mut proxy = XpcValue::dict();
    proxy.insert("sideChannel", XpcValue::Uuid(*side.as_bytes()));
    inner.insert("streamProxy", proxy);

    let req = crate::rsd::core_device_request(Some(feature), inner, action);
    xpc.send_request(&req, true).await?;
    let mut out = Vec::new();
    loop {
        let resp = xpc.receive_response().await?;
        let Some(status) = resp.get("CoreDevice.XPCMessageKey.sideChannelStatus") else {
            return Err(Error(format!("设备未返回流式状态: {}", resp.to_json())));
        };
        if let Some(err) = status.get("receivedError") {
            return Err(Error(format!("{feature} 流失败: {}", err.to_json())));
        }
        if status.get("finishStreaming").is_some() {
            break;
        }
        if let Some(pushing) = status.get("pushing") {
            if let Some(elems) = pushing.get("elements").and_then(|e| e.as_array()) {
                out.extend(elems.iter().cloned());
            }
        }
    }
    Ok(out)
}

/// 列出已安装应用（自动选择 streamapplist / listapps）。
pub async fn list_apps(rsd: &Rsd) -> Result<Vec<XpcValue>> {
    rsd.require_feature(SERVICE_APPSERVICE, FEAT_STREAMAPPLIST).ok();
    let feats = rsd.service_features(SERVICE_APPSERVICE);
    let mut xpc = connect_service(rsd, SERVICE_APPSERVICE).await?;
    let params = apps_request_params();
    if feats.iter().any(|f| f == FEAT_STREAMAPPLIST) {
        return stream_invoke(&mut xpc, FEAT_STREAMAPPLIST, params, None).await;
    }
    let out = core_device_invoke(&mut xpc, Some(FEAT_LISTAPPS), params, None).await?;
    match out {
        XpcValue::Array(a) => Ok(a),
        other => Ok(vec![other]),
    }
}

/// 流式列出进程 token。
pub async fn list_processes(rsd: &Rsd) -> Result<Vec<XpcValue>> {
    let feats = rsd.service_features(SERVICE_APPSERVICE);
    let mut xpc = connect_service(rsd, SERVICE_APPSERVICE).await?;
    if feats.iter().any(|f| f == FEAT_STREAMPROCESSLIST) {
        let params = XpcValue::dict();
        return stream_invoke(&mut xpc, FEAT_STREAMPROCESSLIST, params, None).await;
    }
    let out = core_device_invoke(&mut xpc, Some(FEAT_LISTPROCESSES), XpcValue::dict(), None).await?;
    Ok(out
        .get("processTokens")
        .and_then(|t| t.as_array())
        .map(|a| a.to_vec())
        .unwrap_or_default())
}

pub struct LaunchOptions {
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
    pub terminate_existing: bool,
    pub start_stopped: bool,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            arguments: Vec::new(),
            environment: Vec::new(),
            terminate_existing: true,
            start_stopped: false,
        }
    }
}

pub async fn launch_application(
    rsd: &Rsd,
    bundle_id: &str,
    opts: &LaunchOptions,
) -> Result<XpcValue> {
    rsd.require_feature(SERVICE_APPSERVICE, FEAT_LAUNCHAPPLICATION)?;
    let mut xpc = connect_service(rsd, SERVICE_APPSERVICE).await?;
    let mut spec = XpcValue::dict();
    let mut bid = XpcValue::dict();
    bid.insert("_0", XpcValue::String(bundle_id.to_string()));
    spec.insert("bundleIdentifier", bid);

    let mut options = XpcValue::dict();
    options.insert(
        "arguments",
        XpcValue::Array(opts.arguments.iter().map(|a| XpcValue::String(a.clone())).collect()),
    );
    let mut env = XpcValue::dict();
    for (k, v) in &opts.environment {
        env.insert(k, XpcValue::String(v.clone()));
    }
    options.insert("environmentVariables", env);
    options.insert("standardIOUsesPseudoterminals", XpcValue::Bool(true));
    options.insert("startStopped", XpcValue::Bool(opts.start_stopped));
    options.insert("terminateExisting", XpcValue::Bool(opts.terminate_existing));
    let mut user = XpcValue::dict();
    user.insert("shortName", XpcValue::String("mobile".into()));
    options.insert("user", user);
    // platformSpecificOptions 是 XML plist 字节。
    let plat = plist::Value::Dictionary(plist::Dictionary::new());
    let mut buf = Vec::new();
    plat.to_writer_xml(&mut buf)?;
    options.insert("platformSpecificOptions", XpcValue::Data(buf));

    let mut input = XpcValue::dict();
    input.insert("applicationSpecifier", spec);
    input.insert("options", options);
    input.insert("standardIOIdentifiers", XpcValue::dict());
    core_device_invoke(&mut xpc, Some(FEAT_LAUNCHAPPLICATION), input, None).await
}

// ---------------------------------------------------------------------------
// DeviceInfo
// ---------------------------------------------------------------------------

pub async fn get_device_info(rsd: &Rsd) -> Result<XpcValue> {
    let mut xpc = connect_service(rsd, SERVICE_DEVICEINFO).await?;
    core_device_invoke(&mut xpc, Some(FEAT_GETDEVICEINFO), XpcValue::dict(), None).await
}

pub async fn get_display_info(rsd: &Rsd) -> Result<XpcValue> {
    let mut xpc = connect_service(rsd, SERVICE_DEVICEINFO).await?;
    core_device_invoke(&mut xpc, Some(FEAT_GETDISPLAYINFO), XpcValue::dict(), None).await
}

pub async fn query_mobile_gestalt(rsd: &Rsd, keys: &[String]) -> Result<XpcValue> {
    let mut xpc = connect_service(rsd, SERVICE_DEVICEINFO).await?;
    let mut input = XpcValue::dict();
    input.insert(
        "keys",
        XpcValue::Array(keys.iter().map(|k| XpcValue::String(k.clone())).collect()),
    );
    core_device_invoke(
        &mut xpc,
        Some("com.apple.coredevice.feature.querymobilegestalt"),
        input,
        None,
    )
    .await
}

/// 从 getdisplayinfo 响应中选主显示并返回 (width, height)。
pub fn primary_display_size(info: &XpcValue) -> Option<(u64, u64)> {
    let displays = info.get("displays")?.as_array()?;
    let pick = displays
        .iter()
        .find(|d| d.get("primary").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| displays.first())?;
    let size = pick.get("nativeSize")?;
    let w = size.get("width").and_then(|v| v.as_u64())?;
    let h = size.get("height").and_then(|v| v.as_u64())?;
    Some((w, h))
}

// ---------------------------------------------------------------------------
// DisplayService：媒体流（HID 触控的认证门槛）
// ---------------------------------------------------------------------------

/// 由 pymobiledevice3 的 build_negotiator_offer_video 生成的 bplist 模板，
/// 其中 client call id 处为 36 个字符的占位 UUID "0000...0000"。
pub const VIDEO_OFFER_TEMPLATE_HEX: &str = "62706c6973743030d401020304050607085f10216176634d6564696153747265616d4e65676f746961746f724d65646961426c6f625f101c6176634d6564696153747265616d4e65676f746961746f724d6f64655f101a6176634d6564696153747265616d4f7074696f6e43616c6c49445f10266176634d6564696153747265616d4f7074696f6e52656d6f7465456e64706f696e74496e666f4f10c378dae3601460d4aae2f8b1e6e244460106297b8e6a212e0ea098c4e176660506309b09898d455c8ad3cd27d83a38dccad05a81514a9d238518857c160c0ef6018c098c46bc6199c9a945f9950a867ae67a060e0c5e9c1cafe40518241a1a18bdb83918040e5c7ca80ce428787101390d5b3a85251a12bc583904045a14c0f20db78e7002e5d980622c024f8c2062b3df3101c538209c43d7f5811c0708a7ef9c0c90230054cd28b09a29a3e1c0ddf64b0b0ebc7ccb58c0d4c0c83081911100bd6f404810055f102430303030303030302d303030302d303030302d303030302d3030303030303030303030304f101e080010011a074d616331352c392208323230352e332e312a05323546383000080011003500540071009a01600162018900000000000002010000000000000009000000000000000000000000000001aa";

fn hex_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = (b[i] as char).to_digit(16).unwrap_or(0) as u8;
        let lo = (b[i + 1] as char).to_digit(16).unwrap_or(0) as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

const OFFER_PLACEHOLDER: &[u8] = b"00000000-0000-0000-0000-000000000000";

pub fn video_offer(session_uuid: &str) -> Vec<u8> {
    let mut bytes = hex_decode(VIDEO_OFFER_TEMPLATE_HEX);
    let mut up = session_uuid.to_uppercase().into_bytes();
    up.truncate(36);
    while up.len() < 36 {
        up.push(b'0');
    }
    if let Some(pos) = bytes
        .windows(OFFER_PLACEHOLDER.len())
        .position(|w| w == OFFER_PLACEHOLDER)
    {
        bytes[pos..pos + 36].copy_from_slice(&up[..36]);
    }
    bytes
}

pub struct MediaStreamInfo {
    pub session_uuid: String,
    pub receiver_port: u16,
    pub receiver_ip: String,
    pub response: XpcValue,
}

fn parse_version(v: &str) -> (u32, u32) {
    let mut it = v.trim().split('.');
    let a = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let b = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (a, b)
}

/// 启动一个视频媒体流（绑定在用户态栈的 UDP 端口上，数据直接丢弃）。
/// 所需 iOS 版本 >= 27.0（Apple 的 startmediastream 约束）。
pub async fn start_video_stream(rsd: &Rsd, display_id: i64) -> Result<MediaStreamInfo> {
    let ver = rsd.product_version();
    if parse_version(&ver) < (27, 0) {
        bail!("屏幕流需要 iOS 27.0 及以上，当前设备为 {ver}");
    }
    let session_uuid = uuid::Uuid::new_v4().to_string();
    // 在用户态栈上绑定一个 UDP 接收端口（RTP 内容直接丢弃）。
    let mut port = 0u16;
    for _ in 0..64 {
        let candidate = 41000 + rand::random::<u16>() % 20000;
        if rsd.net.bind_udp(candidate).await.is_ok() {
            port = candidate;
            break;
        }
    }
    if port == 0 {
        bail!("无法在用户态网络栈上绑定 UDP 媒体端口");
    }

    let mut xpc = connect_service(rsd, SERVICE_DISPLAY).await?;
    let mut req = XpcValue::dict();
    req.insert("clientSupportedFeatures", XpcValue::UInt64(140));
    req.insert("direction", XpcValue::String("output".into()));
    req.insert("negotiatorOffer", XpcValue::Data(video_offer(&session_uuid)));
    let mut options = XpcValue::dict();
    options.insert("AVCMediaStreamNegotiatorAccessNetworkType", int_wrap(1));
    options.insert("AVCMediaStreamNegotiatorTransportProtocolType", int_wrap(2));
    options.insert("CoreDeviceVideoDisplayMode", string_wrap("DisplayByID"));
    options.insert("VideoStreamForDisplayID", int_wrap(display_id));
    let sid = uuid::Uuid::parse_str(&session_uuid).unwrap();
    options.insert("avcMediaStreamOptionClientSessionID", uuid_wrap(sid));
    req.insert("options", options);
    req.insert("receiverIP", XpcValue::String(rsd.local_ip.to_string()));
    req.insert("receiverPort", XpcValue::UInt64(port as u64));
    req.insert("senderIP", XpcValue::String(rsd.server_ip.to_string()));
    req.insert("timeout", XpcValue::UInt64(20));
    req.insert("type", XpcValue::String("video".into()));

    let resp = match tokio::time::timeout(
        std::time::Duration::from_secs(12),
        core_device_invoke(&mut xpc, Some(FEAT_STARTMEDIASTREAM), req, Some(ACTION_MEDIASTREAM_START)),
    )
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return Err(e),
        Err(_) => bail!("启动媒体流超时：设备的 mediastream/dtuhidd 守护进程可能卡死，请重启设备后重试"),
    };
    Ok(MediaStreamInfo {
        session_uuid,
        receiver_port: port,
        receiver_ip: rsd.local_ip.to_string(),
        response: resp,
    })
}

pub async fn stop_media_stream(rsd: &Rsd, stop_all: bool) -> Result<()> {
    let mut xpc = connect_service(rsd, SERVICE_DISPLAY).await?;
    let mut req = XpcValue::dict();
    req.insert("stopAll", XpcValue::Bool(stop_all));
    let _ = core_device_invoke(
        &mut xpc,
        Some(FEAT_STOPMEDIASTREAM),
        req,
        Some(ACTION_MEDIASTREAM_STOP),
    )
    .await;
    Ok(())
}

// ---------------------------------------------------------------------------
// UniversalHID
// ---------------------------------------------------------------------------

pub struct HidService {
    xpc: RemoteXpc,
}

impl HidService {
    pub async fn connect(rsd: &Rsd) -> Result<Self> {
        let xpc = connect_service(rsd, SERVICE_HID).await?;
        Ok(Self { xpc })
    }

    pub async fn list_connected_services(&mut self) -> Result<XpcValue> {
        let mut req = XpcValue::dict();
        req.insert("featureIdentifier", XpcValue::String(FEAT_UNIVERSALHID.into()));
        req.insert("messageType", XpcValue::String("Request".into()));
        let mut payload = XpcValue::dict();
        payload.insert("connectedServices", XpcValue::dict());
        req.insert("payload", payload);
        self.xpc.send_receive_request(&req).await
    }

    /// 发送原始 HID report 到指定 surface。
    pub async fn send_report(&mut self, service_id: u64, report: &[u8]) -> Result<()> {
        let mut req = XpcValue::dict();
        req.insert("featureIdentifier", XpcValue::String(FEAT_UNIVERSALHID.into()));
        req.insert("messageType", XpcValue::String("Request".into()));
        let mut send = XpcValue::dict();
        send.insert("_0", XpcValue::Data(report.to_vec()));
        send.insert("_1", XpcValue::UInt64(service_id));
        let mut payload = XpcValue::dict();
        payload.insert("send", send);
        req.insert("payload", payload);
        self.xpc.send_request(&req, false).await
    }

    pub async fn send_touch(
        &mut self,
        state: u8,
        x: u16,
        y: u16,
        service_id: u64,
        ts: Option<u64>,
    ) -> Result<()> {
        let report = build_touchscreen_report(&[(state, x, y)], ts);
        self.send_report(service_id, &report).await
    }
}

fn now_ts48() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    ns & ((1u64 << 48) - 1)
}

/// 构造 58 字节 mainTouchscreen HID 报告（report id 0x09）。
pub fn build_touchscreen_report(slots: &[(u8, u16, u16)], timestamp: Option<u64>) -> Vec<u8> {
    let ts = timestamp.unwrap_or_else(now_ts48) & ((1u64 << 48) - 1);
    let mut r = vec![0u8; 58];
    r[0] = 0x09;
    r[1] = slots.len() as u8;
    r[2] = 5;
    for (i, (state, x, y)) in slots.iter().enumerate().take(5) {
        let off = 3 + i * 5;
        r[off] = *state;
        r[off + 1..off + 3].copy_from_slice(&x.to_le_bytes());
        r[off + 3..off + 5].copy_from_slice(&y.to_le_bytes());
    }
    r[40] = 0x02;
    r[44..50].copy_from_slice(&ts.to_le_bytes()[..6]);
    r
}

pub fn build_digitizer_report(x: i32, y: i32, timestamp: Option<u64>) -> Vec<u8> {
    let ts = timestamp.unwrap_or_else(now_ts48) & ((1u64 << 48) - 1);
    let mut r = vec![0u8; 19];
    r[0] = 0x13;
    r[1..5].copy_from_slice(&x.to_le_bytes());
    r[5..9].copy_from_slice(&y.to_le_bytes());
    r[11..17].copy_from_slice(&ts.to_le_bytes()[..6]);
    r
}

/// 打开一个带认证媒体流的 HID 会话；调用方负责在结束时 stop。
pub struct TouchSession {
    pub hid: HidService,
    pub stream: MediaStreamInfo,
}

pub async fn touch_session(rsd: &Rsd, display_id: i64) -> Result<TouchSession> {
    let stream = start_video_stream(rsd, display_id).await?;
    tokio::time::sleep(std::time::Duration::from_millis(TOUCH_AUTH_SETTLE_MS)).await;
    let hid = HidService::connect(rsd).await?;
    Ok(TouchSession { hid, stream })
}

impl TouchSession {
    pub async fn finish(self, rsd: &Rsd) {
        let _ = stop_media_stream(rsd, true).await;
    }
}

/// 在某特征存在时确认；用于列出可用特性时的调试输出。
pub fn has_feature(rsd: &Rsd, service: &str, feature: &str) -> bool {
    rsd.service_features(service).iter().any(|f| f == feature)
}

/// 保留 FLAG_WANTING_REPLY 引用避免未使用告警。
pub fn _keep(_: u32) -> u32 {
    FLAG_WANTING_REPLY
}