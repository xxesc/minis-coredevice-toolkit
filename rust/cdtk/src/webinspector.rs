//! WebInspector (com.apple.webinspector) 轻量客户端：枚举页面 + Inspector 会话 + Runtime.evaluate。
//! 采用顺序 pump 设计（单线程 tokio 上不需要后台接收任务），只覆写 cdtk-inspect 需要的协议子集。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::rsd::Rsd;
use crate::service::ServiceConn;

pub const WIR_RSD_SERVICE: &str = "com.apple.webinspector.shim.remote";

#[derive(Clone, Debug)]
pub struct Page {
    pub id: i64,
    pub typ: String,
    pub title: String,
    pub url: String,
    pub raw: plist::Dictionary,
}

#[derive(Clone, Debug)]
pub struct App {
    pub id: String,
    pub name: String,
    pub bundle: String,
    pub active: bool,
    pub proxy: bool,
    pub ready: bool,
}

pub struct WebInspector {
    svc: ServiceConn,
    pub conn_id: String,
    pub apps: Vec<App>,
    pub listings: BTreeMap<String, BTreeMap<i64, plist::Dictionary>>,
    received: HashSet<String>,
    results: HashMap<i64, serde_json::Value>,
    events: HashMap<String, VecDeque<serde_json::Value>>,
    closed: bool,
    saw_connected_list: bool,
}

impl WebInspector {
    pub async fn connect(rsd: &Rsd) -> Result<Self> {
        let svc = rsd.start_lockdown_service(WIR_RSD_SERVICE).await?;
        let mut wi = WebInspector {
            svc,
            conn_id: uuid::Uuid::new_v4().to_string().to_uppercase(),
            apps: Vec::new(),
            listings: BTreeMap::new(),
            received: HashSet::new(),
            results: HashMap::new(),
            events: HashMap::new(),
            closed: false,
            saw_connected_list: false,
        };
        wi.send_message("_rpc_reportIdentifier:", plist::Dictionary::new()).await?;
        // 握手：读到 connectedApplicationList（可能先来 reportCurrentState）。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match wi.pump_one(left).await {
                Ok(true) => {
                    if wi.saw_connected_list {
                        break;
                    }
                }
                Ok(false) => break,
                Err(_) => break,
            }
        }
        Ok(wi)
    }

    async fn send_message(&mut self, selector: &str, mut args: plist::Dictionary) -> Result<()> {
        if self.closed {
            return Err(Error("WebInspector 连接已关闭".into()));
        }
        args.insert(
            "WIRConnectionIdentifierKey".into(),
            plist::Value::String(self.conn_id.clone()),
        );
        let mut msg = plist::Dictionary::new();
        msg.insert("__selector".into(), plist::Value::String(selector.into()));
        msg.insert("__argument".into(), plist::Value::Dictionary(args));
        self.svc.send_plist(&plist::Value::Dictionary(msg)).await?;
        self.svc.send_plist(&plist::Value::String(" ".into())).await?;
        Ok(())
    }

    fn handle_message(&mut self, msg: &plist::Value) -> Result<()> {
        let Some(d) = msg.as_dictionary() else { return Ok(()) };
        let Some(sel) = d.get("__selector").and_then(|v| v.as_string()) else {
            return Ok(());
        };
        let Some(arg) = d.get("__argument").and_then(|v| v.as_dictionary()) else {
            return Ok(());
        };
        match sel {
            "_rpc_reportConnectedApplicationList:" => {
                self.saw_connected_list = true;
                self.apps.clear();
                self.listings.clear();
                if let Some(apps) = arg
                    .get("WIRApplicationDictionaryKey")
                    .and_then(|v| v.as_dictionary())
                {
                    for (k, v) in apps.iter() {
                        if let Some(ad) = v.as_dictionary() {
                            self.apps.push(parse_app(k, ad));
                        }
                    }
                }
            }
            "_rpc_applicationUpdated:" | "_rpc_applicationConnected:" => {
                if let Some(id) = arg.get("WIRApplicationIdentifierKey").and_then(|v| v.as_string()) {
                    let app = parse_app(id, arg);
                    if let Some(pos) = self.apps.iter().position(|a| a.id == app.id) {
                        self.apps[pos] = app;
                    } else {
                        self.apps.push(app);
                    }
                }
            }
            "_rpc_applicationDisconnected:" => {
                if let Some(id) = arg.get("WIRApplicationIdentifierKey").and_then(|v| v.as_string()) {
                    self.apps.retain(|a| a.id != id);
                    self.listings.remove(id);
                }
            }
            "_rpc_applicationSentListing:" => {
                if let Some(app_id) = arg.get("WIRApplicationIdentifierKey").and_then(|v| v.as_string()).map(|s| s.to_string()) {
                    let mut pages: BTreeMap<i64, plist::Dictionary> = BTreeMap::new();
                    if let Some(list) = arg.get("WIRListingKey").and_then(|v| v.as_dictionary()) {
                        for (key, val) in list.iter() {
                            if let Some(pd) = val.as_dictionary() {
                                let id = pd
                                    .get("WIRPageIdentifierKey")
                                    .and_then(|v| {
                                        v.as_signed_integer()
                                            .or_else(|| v.as_unsigned_integer().map(|u| u as i64))
                                    })
                                    .or_else(|| key.parse::<i64>().ok())
                                    .unwrap_or(0);
                                pages.insert(id, pd.clone());
                            }
                        }
                    }
                    self.listings.insert(app_id.clone(), pages);
                    self.received.insert(app_id);
                }
            }
            "_rpc_applicationSentData:" => {
                let dest = arg
                    .get("WIRDestinationKey")
                    .and_then(|v| v.as_string())
                    .unwrap_or_default()
                    .to_string();
                let data_bytes: Vec<u8> = match arg.get("WIRMessageDataKey") {
                    Some(plist::Value::Data(b)) => b.clone(),
                    Some(plist::Value::String(s)) => s.as_bytes().to_vec(),
                    _ => return Ok(()),
                };
                if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&data_bytes) {
                    if let Some(id) = json.get("id").and_then(|v| v.as_i64()) {
                        self.results.insert(id, json);
                    } else {
                        self.events.entry(dest).or_default().push_back(json);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// 读取并处理一条消息；返回 Ok(false) 表示超时/连接关闭。
    async fn pump_one(&mut self, timeout: Duration) -> Result<bool> {
        let res = tokio::time::timeout(timeout, self.svc.recv_plist()).await;
        match res {
            Ok(Ok(v)) => {
                self.handle_message(&v)?;
                Ok(true)
            }
            Ok(Err(e)) => {
                self.closed = true;
                Err(e)
            }
            Err(_) => Ok(false), // timeout
        }
    }

    pub async fn get_open_pages(&mut self) -> Result<()> {
        self.received.clear();
        let ids: Vec<String> = self.apps.iter().map(|a| a.id.clone()).collect();
        for id in &ids {
            let mut args = plist::Dictionary::new();
            args.insert(
                "WIRApplicationIdentifierKey".into(),
                plist::Value::String(id.clone()),
            );
            self.send_message("_rpc_forwardGetListing:", args).await?;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1800);
        while tokio::time::Instant::now() < deadline {
            let done = ids.iter().all(|id| self.received.contains(id));
            if done {
                break;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.pump_one(left.min(Duration::from_millis(300))).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(_) => break,
            }
        }
        Ok(())
    }

    pub async fn refresh_with_retries(&mut self) -> Result<()> {
        if self.apps.is_empty() {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            while tokio::time::Instant::now() < deadline && self.apps.is_empty() {
                let _ = self.pump_one(Duration::from_millis(200)).await;
            }
        }
        self.get_open_pages().await
    }

    pub fn pages_for(&self, app_id: &str) -> Vec<Page> {
        let mut out = Vec::new();
        if let Some(pages) = self.listings.get(app_id) {
            for (id, pd) in pages {
                out.push(parse_page(*id, pd));
            }
        }
        out
    }

    pub async fn open_inspector(
        &mut self,
        app_id: &str,
        page_id: i64,
        page_type: &str,
    ) -> Result<InspectorSession> {
        let session_id = uuid::Uuid::new_v4().to_string().to_uppercase();
        let mut args = plist::Dictionary::new();
        args.insert(
            "WIRApplicationIdentifierKey".into(),
            plist::Value::String(app_id.to_string()),
        );
        args.insert("WIRPageIdentifierKey".into(), plist::Value::Integer(page_id.into()));
        args.insert("WIRSenderKey".into(), plist::Value::String(session_id.clone()));
        args.insert("WIRMessageDataTypeChunkSupportedKey".into(), plist::Value::Integer(0.into()));
        args.insert("WIRAutomaticallyPause".into(), plist::Value::Boolean(false));
        self.send_message("_rpc_forwardSocketSetup:", args).await?;

        let mut target_id = None;
        if page_type != "WIRTypeJavaScript" {
            // 等待 Target.targetCreated 事件（params.targetInfo）
            let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
            loop {
                // 先检查已排队事件
                if let Some(ev) = self.take_target_event(&session_id) {
                    target_id = Some(ev);
                    break;
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(Error("等待 WebInspector Target.targetCreated 超时".into()));
                }
                match self.pump_one((deadline - now).min(Duration::from_millis(300))).await {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(InspectorSession {
            session_id,
            app_id: app_id.to_string(),
            page_id,
            target_id,
            protocol_id: 1,
            message_id: 1,
        })
    }

    fn take_target_event(&mut self, session_id: &str) -> Option<String> {
        let q = self.events.get_mut(session_id)?;
        let mut pos = None;
        for (i, ev) in q.iter().enumerate() {
            if ev.pointer("/params/targetInfo/targetId").is_some() {
                pos = Some(i);
                break;
            }
        }
        let i = pos?;
        let ev = q.remove(i)?;
        ev.pointer("/params/targetInfo/targetId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    }

    async fn send_socket_data(
        &mut self,
        sess: &InspectorSession,
        data: &serde_json::Value,
    ) -> Result<()> {
        let mut args = plist::Dictionary::new();
        args.insert(
            "WIRApplicationIdentifierKey".into(),
            plist::Value::String(sess.app_id.clone()),
        );
        args.insert("WIRPageIdentifierKey".into(), plist::Value::Integer(sess.page_id.into()));
        args.insert(
            "WIRSessionIdentifierKey".into(),
            plist::Value::String(sess.session_id.clone()),
        );
        args.insert(
            "WIRSenderKey".into(),
            plist::Value::String(sess.session_id.clone()),
        );
        args.insert(
            "WIRSocketDataKey".into(),
            plist::Value::Data(serde_json::to_vec(data).unwrap_or_default()),
        );
        self.send_message("_rpc_forwardSocketData:", args).await
    }

    /// 通过 Inspector 会话发送一条 CDP 命令并等待其响应 JSON（已解包 Target.dispatchMessageFromTarget）。
    pub async fn cdp_command(
        &mut self,
        sess: &mut InspectorSession,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        if let Some(target_id) = sess.target_id.clone() {
            let inner_id = sess.message_id;
            sess.message_id += 1;
            let inner = serde_json::json!({
                "method": method,
                "params": params,
                "id": inner_id,
            });
            let proto_id = sess.protocol_id;
            sess.protocol_id += 1;
            let outer = serde_json::json!({
                "method": "Target.sendMessageToTarget",
                "params": {
                    "targetId": target_id,
                    "message": serde_json::to_string(&inner).unwrap_or_default(),
                },
                "id": proto_id,
            });
            self.send_socket_data(sess, &outer).await?;
            self.wait_dispatch_response(sess, inner_id).await
        } else {
            let id = sess.protocol_id;
            sess.protocol_id += 1;
            let msg = serde_json::json!({
                "method": method,
                "params": params,
                "id": id,
            });
            self.send_socket_data(sess, &msg).await?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                if let Some(v) = self.results.remove(&id) {
                    return Ok(v);
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(Error(format!("等待 WebInspector 响应超时: {method}")));
                }
                match self.pump_one((deadline - now).min(Duration::from_millis(300))).await {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => return Err(e),
                }
            }
        }
    }

    async fn wait_dispatch_response(
        &mut self,
        sess: &mut InspectorSession,
        inner_id: i64,
    ) -> Result<serde_json::Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            // 检查已排队事件
            if let Some(q) = self.events.get_mut(&sess.session_id) {
                let mut found = None;
                let mut idx = 0;
                while idx < q.len() {
                    let ev = &q[idx];
                    let m = ev.get("method").and_then(|v| v.as_str());
                    if m == Some("Target.dispatchMessageFromTarget") {
                        let msg_str = ev
                            .pointer("/params/message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if let Ok(inner) = serde_json::from_str::<serde_json::Value>(msg_str) {
                            if inner.get("id").and_then(|v| v.as_i64()) == Some(inner_id) {
                                found = Some(q.remove(idx).unwrap());
                                break;
                            }
                        }
                    } else if m == Some("Target.didCommitProvisionalTarget") {
                        if let Some(new_id) = ev.pointer("/params/newTargetId").and_then(|v| v.as_str()) {
                            sess.target_id = Some(new_id.to_string());
                        }
                        q.remove(idx);
                        continue;
                    }
                    idx += 1;
                }
                if let Some(ev) = found {
                    return Ok(ev);
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(Error("等待 WebInspector Target 响应超时".into()));
            }
            match self.pump_one((deadline - now).min(Duration::from_millis(300))).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub async fn evaluate(
        &mut self,
        sess: &mut InspectorSession,
        expression: &str,
        return_by_value: bool,
    ) -> Result<serde_json::Value> {
        let params = serde_json::json!({
            "expression": expression,
            "objectGroup": "console",
            "includeCommandLineAPI": true,
            "doNotPauseOnExceptionsAndMuteConsole": false,
            "silent": false,
            "returnByValue": return_by_value,
            "generatePreview": true,
            "userGesture": true,
            "awaitPromise": false,
            "replMode": true,
            "allowUnsafeEvalBlockedByCSP": false,
            "uniqueContextId": "0.1",
        });
        let response = self.cdp_command(sess, "Runtime.evaluate", params).await?;
        let inner: serde_json::Value = if sess.target_id.is_some() {
            let s = response
                .pointer("/params/message")
                .and_then(|v| v.as_str())
                .unwrap_or("{}");
            serde_json::from_str(s).unwrap_or(serde_json::Value::Null)
        } else {
            response
        };
        if let Some(err) = inner.get("error") {
            return Err(Error(format!(
                "WebInspector 命令失败: {}",
                err.get("message").and_then(|v| v.as_str()).unwrap_or("unknown error")
            )));
        }
        let result = inner
            .pointer("/result/result")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        if result.get("subtype").and_then(|v| v.as_str()) == Some("error") {
            let desc = result
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("JavaScript 执行异常");
            return Err(Error(format!("InspectorEvaluateError: {desc}")));
        }
        let typ = result.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match typ {
            "undefined" => Ok(serde_json::Value::Null),
            "bigint" => Ok(result
                .get("description")
                .cloned()
                .unwrap_or(serde_json::Value::Null)),
            "object" => {
                if let Some(v) = result.get("value") {
                    if !v.is_null() {
                        return Ok(v.clone());
                    }
                }
                Ok(result
                    .get("description")
                    .cloned()
                    .unwrap_or(serde_json::Value::String("[object]".into())))
            }
            "function" => Ok(result
                .get("description")
                .cloned()
                .unwrap_or_else(|| serde_json::Value::String("[Function]".into()))),
            _ => {
                if let Some(v) = result.get("value") {
                    Ok(v.clone())
                } else {
                    Ok(result
                        .get("description")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null))
                }
            }
        }
    }

    pub async fn close_session(&mut self, sess: &InspectorSession) {
        let mut args = plist::Dictionary::new();
        args.insert(
            "WIRApplicationIdentifierKey".into(),
            plist::Value::String(sess.app_id.clone()),
        );
        args.insert("WIRPageIdentifierKey".into(), plist::Value::Integer(sess.page_id.into()));
        args.insert("WIRSenderKey".into(), plist::Value::String(sess.session_id.clone()));
        let _ = self.send_message("_rpc_forwardDidClose:", args).await;
    }
}

// 额外状态字段（放在 impl 外以保持结构体初始化简洁）
impl WebInspector {
    pub fn has_apps(&self) -> bool {
        !self.apps.is_empty()
    }
}

pub struct InspectorSession {
    pub session_id: String,
    pub app_id: String,
    pub page_id: i64,
    pub target_id: Option<String>,
    pub protocol_id: i64,
    pub message_id: i64,
}

fn parse_app(key: &str, d: &plist::Dictionary) -> App {
    let id = d
        .get("WIRApplicationIdentifierKey")
        .and_then(|v| v.as_string())
        .map(|s| s.to_string())
        .unwrap_or_else(|| key.to_string());
    let name = d
        .get("WIRApplicationNameKey")
        .and_then(|v| v.as_string())
        .map(|s| s.to_string())
        .unwrap_or_else(|| id.clone());
    let bundle = d
        .get("WIRApplicationBundleIdentifierKey")
        .and_then(|v| v.as_string())
        .map(|s| s.to_string())
        .unwrap_or_default();
    App {
        id,
        name,
        bundle,
        active: d.get("WIRIsApplicationActiveKey").and_then(|v| v.as_boolean()).unwrap_or(false),
        proxy: d.get("WIRIsApplicationProxyKey").and_then(|v| v.as_boolean()).unwrap_or(false),
        ready: d.get("WIRIsApplicationReadyKey").and_then(|v| v.as_boolean()).unwrap_or(false),
    }
}

fn parse_page(id: i64, d: &plist::Dictionary) -> Page {
    let typ = d
        .get("WIRTypeKey")
        .and_then(|v| v.as_string())
        .unwrap_or("WIRTypeWebPage")
        .to_string();
    let title = d
        .get("WIRTitleKey")
        .and_then(|v| v.as_string())
        .unwrap_or("")
        .to_string();
    let url = d
        .get("WIRURLKey")
        .and_then(|v| v.as_string())
        .unwrap_or("")
        .to_string();
    Page {
        id,
        typ,
        title,
        url,
        raw: d.clone(),
    }
}