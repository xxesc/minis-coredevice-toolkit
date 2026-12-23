//! 最小 DTX / Instruments (dtservicehub) 客户端：消息编解码 + NSKeyedArchive + processcontrol。

use plist::{Dictionary, Uid, Value};
use serde_json::{json, Map as JsonMap, Value as Json};

use crate::error::{Error, Result};
use crate::net::TcpConn;
use crate::rsd::Rsd;
use crate::util::{plist_from_bytes, plist_to_binary};

const DTX_MAGIC: u32 = 0x1F3D_5B79;
const FRAG_HEADER_SIZE: usize = 32;
const PAYLOAD_HEADER_SIZE: usize = 16;
const MAX_MESSAGE_SIZE: usize = 128 * 1024 * 1024;

pub const MSG_OK: u8 = 0;
pub const MSG_DISPATCH: u8 = 2;
pub const MSG_OBJECT: u8 = 3;
pub const MSG_ERROR: u8 = 4;

const FLAG_EXPECTS_REPLY: u32 = 1;

fn plist_int_i64(i: &plist::Integer) -> i64 {
    i.as_signed().or_else(|| i.as_unsigned().map(|u| u as i64)).unwrap_or(0)
}

// ───────────────────────── NSKeyedArchive ─────────────────────────

struct Archiver {
    objects: Vec<Value>,
}

impl Archiver {
    fn new() -> Self {
        Archiver {
            objects: vec![Value::String("$null".into())],
        }
    }

    fn add_class(&mut self, name: &str) -> u64 {
        let mut d = Dictionary::new();
        d.insert(
            "$classes".into(),
            Value::Array(vec![
                Value::String(name.into()),
                Value::String("NSObject".into()),
            ]),
        );
        d.insert("$classname".into(), Value::String(name.into()));
        self.objects.push(Value::Dictionary(d));
        (self.objects.len() - 1) as u64
    }

    fn add_object(&mut self, v: &Json) -> u64 {
        match v {
            Json::Null => {
                self.objects.push(Value::String("$null".into()));
                (self.objects.len() - 1) as u64
            }
            Json::Bool(b) => {
                self.objects.push(Value::Boolean(*b));
                (self.objects.len() - 1) as u64
            }
            Json::Number(n) => {
                if let Some(i) = n.as_i64() {
                    self.objects.push(Value::Integer(i.into()));
                } else if let Some(u) = n.as_u64() {
                    self.objects.push(Value::Integer((u as i64).into()));
                } else {
                    self.objects.push(Value::Real(n.as_f64().unwrap_or(0.0)));
                }
                (self.objects.len() - 1) as u64
            }
            Json::String(s) => {
                self.objects.push(Value::String(s.clone()));
                (self.objects.len() - 1) as u64
            }
            Json::Array(arr) => {
                let mut refs = Vec::with_capacity(arr.len());
                for item in arr {
                    refs.push(Value::Uid(Uid::new(self.add_object(item))));
                }
                let class = self.add_class("NSArray");
                let mut d = Dictionary::new();
                d.insert("$class".into(), Value::Uid(Uid::new(class)));
                d.insert("NS.objects".into(), Value::Array(refs));
                self.objects.push(Value::Dictionary(d));
                (self.objects.len() - 1) as u64
            }
            Json::Object(map) => {
                let mut keys = Vec::with_capacity(map.len());
                let mut vals = Vec::with_capacity(map.len());
                for (k, val) in map {
                    let ku = self.add_object(&Json::String(k.clone()));
                    keys.push(Value::Uid(Uid::new(ku)));
                    let vu = self.add_object(val);
                    vals.push(Value::Uid(Uid::new(vu)));
                }
                let class = self.add_class("NSDictionary");
                let mut d = Dictionary::new();
                d.insert("$class".into(), Value::Uid(Uid::new(class)));
                d.insert("NS.keys".into(), Value::Array(keys));
                d.insert("NS.objects".into(), Value::Array(vals));
                self.objects.push(Value::Dictionary(d));
                (self.objects.len() - 1) as u64
            }
        }
    }

    fn archive(mut self, v: &Json) -> Result<Vec<u8>> {
        // 预留 UID(1) 作为 root；嵌套对象从 UID(2) 开始分配，最后把 root 填回槽位 1。
        self.objects.push(Value::String("$null".into())); // placeholder at index 1
        let idx = self.add_object(v);
        let root_obj = self.objects[idx as usize].clone();
        self.objects[1] = root_obj;
        self.objects.remove(idx as usize);
        let mut top = Dictionary::new();
        top.insert("root".into(), Value::Uid(Uid::new(1u64)));
        let mut d = Dictionary::new();
        d.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
        d.insert("$version".into(), Value::Integer(100000.into()));
        d.insert("$top".into(), Value::Dictionary(top));
        d.insert("$objects".into(), Value::Array(std::mem::take(&mut self.objects)));
        plist_to_binary(&Value::Dictionary(d))
    }
}

pub fn nskeyed_archive(v: &Json) -> Result<Vec<u8>> {
    Archiver::new().archive(v)
}

fn uid_of(v: &Value) -> Option<usize> {
    match v {
        Value::Uid(u) => Some(u.get() as usize),
        _ => None,
    }
}

fn decode_archived_obj(objects: &[Value], idx: usize, depth: usize) -> Json {
    if depth > 32 || idx >= objects.len() {
        return Json::Null;
    }
    let Some(obj) = objects.get(idx) else {
        return Json::Null;
    };
    match obj {
        Value::String(s) => {
            if s == "$null" {
                Json::Null
            } else {
                Json::String(s.clone())
            }
        }
        Value::Boolean(b) => Json::Bool(*b),
        Value::Integer(i) => json!(plist_int_i64(i)),
        Value::Real(f) => json!(*f),
        Value::Data(d) => Json::String(format!("<{} bytes>", d.len())),
        Value::Date(d) => Json::String(d.to_xml_format()),
        Value::Uid(u) => decode_archived_obj(objects, u.get() as usize, depth + 1),
        Value::Array(_) => Json::Null,
        Value::Dictionary(d) => {
            let class_name = d
                .get("$class")
                .and_then(uid_of)
                .and_then(|ci| objects.get(ci))
                .and_then(|cv| cv.as_dictionary())
                .and_then(|cd| cd.get("$classname"))
                .and_then(|s| s.as_string())
                .unwrap_or("NSDictionary")
                .to_string();
            if class_name.contains("String") {
                return d
                    .get("NS.string")
                    .and_then(|v| v.as_string())
                    .map(|s| Json::String(s.to_string()))
                    .unwrap_or(Json::Null);
            }
            if class_name.contains("Dictionary") || class_name == "NSError" {
                let keys = d.get("NS.keys").and_then(|v| v.as_array());
                let vals = d.get("NS.objects").and_then(|v| v.as_array());
                if let (Some(keys), Some(vals)) = (keys, vals) {
                    let mut map = JsonMap::new();
                    for (k, v) in keys.iter().zip(vals.iter()) {
                        let key = match k {
                            Value::Uid(u) => {
                                decode_archived_obj(objects, u.get() as usize, depth + 1)
                            }
                            Value::String(s) => Json::String(s.clone()),
                            _ => Json::Null,
                        };
                        let ks = match key {
                            Json::String(s) => s,
                            other => other.to_string(),
                        };
                        let val = match v {
                            Value::Uid(u) => {
                                decode_archived_obj(objects, u.get() as usize, depth + 1)
                            }
                            other => decode_archived_obj(objects, 0, depth + 1).tap_none(other),
                        };
                        map.insert(ks, val);
                    }
                    return Json::Object(map);
                }
                // 无 NS.keys 的 NSError/字典：直接把标量字段转 JSON
                let mut map = JsonMap::new();
                for (k, v) in d {
                    if k == "$class" {
                        continue;
                    }
                    let val = match v {
                        Value::Uid(u) => decode_archived_obj(objects, u.get() as usize, depth + 1),
                        Value::String(s) => Json::String(s.clone()),
                        Value::Integer(i) => json!(plist_int_i64(i)),
                        Value::Boolean(b) => Json::Bool(*b),
                        _ => Json::Null,
                    };
                    map.insert(k.clone(), val);
                }
                return Json::Object(map);
            }
            if class_name.contains("Array") || class_name.contains("Set") {
                if let Some(items) = d.get("NS.objects").and_then(|v| v.as_array()) {
                    let out: Vec<Json> = items
                        .iter()
                        .map(|it| match it {
                            Value::Uid(u) => {
                                decode_archived_obj(objects, u.get() as usize, depth + 1)
                            }
                            Value::String(s) => Json::String(s.clone()),
                            Value::Integer(i) => json!(plist_int_i64(i)),
                            Value::Boolean(b) => Json::Bool(*b),
                            _ => Json::Null,
                        })
                        .collect();
                    return Json::Array(out);
                }
            }
            if class_name.contains("Number") {
                for k in ["NS.number", "NS.int", "NS.double"] {
                    if let Some(v) = d.get(k) {
                        return match v {
                            Value::Integer(i) => json!(plist_int_i64(i)),
                            Value::Real(f) => json!(*f),
                            Value::Boolean(b) => Json::Bool(*b),
                            _ => Json::Null,
                        };
                    }
                }
            }
            Json::Null
        }
        _ => Json::Null,
    }
}

trait TapNone {
    fn tap_none(self, fallback: &Value) -> Json;
}
impl TapNone for Json {
    fn tap_none(self, fallback: &Value) -> Json {
        match fallback {
            Value::String(s) => Json::String(s.clone()),
            Value::Integer(i) => json!(plist_int_i64(i)),
            Value::Boolean(b) => Json::Bool(*b),
            Value::Real(f) => json!(*f),
            _ => Json::Null,
        }
    }
}

/// 解码 NSKeyedArchiver 归档；失败时退化为普通 plist → JSON。
pub fn nskeyed_unarchive(data: &[u8]) -> Result<Json> {
    let pl = plist_from_bytes(data)?;
    let Some(d) = pl.as_dictionary() else {
        return Ok(crate::util::plist_to_json(&pl));
    };
    if let Some(objs) = d.get("$objects").and_then(|v| v.as_array()) {
        let root_idx = d
            .get("$top")
            .and_then(|v| v.as_dictionary())
            .and_then(|t| t.get("root"))
            .and_then(uid_of)
            .unwrap_or(1);
        return Ok(decode_archived_obj(objs, root_idx, 0));
    }
    Ok(crate::util::plist_to_json(&pl))
}

// ───────────────────────── MessageAux ─────────────────────────

/// DTX aux 参数。非原语类型一律被 NSKeyedArchive 编码为 PBuf。
pub enum Arg {
    Int32(i32),
    Int64(i64),
    Str(String),
    Archived(Json),
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn push_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn push_i64(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn encode_primitive_arg(out: &mut Vec<u8>, a: &Arg) -> Result<()> {
    match a {
        Arg::Int32(v) => {
            push_u32(out, 3);
            push_i32(out, *v);
        }
        Arg::Int64(v) => {
            push_u32(out, 6);
            push_i64(out, *v);
        }
        Arg::Str(s) => {
            push_u32(out, 1);
            push_u32(out, s.len() as u32);
            out.extend_from_slice(s.as_bytes());
        }
        Arg::Archived(v) => {
            let blob = nskeyed_archive(v)?;
            push_u32(out, 2);
            push_u32(out, blob.len() as u32);
            out.extend_from_slice(&blob);
        }
    }
    Ok(())
}

/// 构建 `PDict{PNull: [args...]}` 的 aux 字节；空参数返回空。
pub fn build_aux(args: &[Arg]) -> Result<Vec<u8>> {
    if args.is_empty() {
        return Ok(Vec::new());
    }
    let mut body = Vec::new();
    for a in args {
        push_u32(&mut body, 10); // PNULL key tag
        encode_primitive_arg(&mut body, a)?;
    }
    let mut out = Vec::with_capacity(16 + body.len());
    push_u32(&mut out, 0x1F0);
    push_u32(&mut out, 0);
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

// ───────────────────────── DTX 帧 ─────────────────────────

pub struct DtxMessage {
    pub msg_type: u8,
    pub identifier: u32,
    pub conversation_index: u32,
    pub channel_code: i32,
    pub aux_data: Vec<u8>,
    pub payload_data: Vec<u8>,
}

impl DtxMessage {
    pub fn payload_json(&self) -> Option<Json> {
        if self.payload_data.is_empty() {
            return None;
        }
        nskeyed_unarchive(&self.payload_data)
            .or_else(|_| plist_from_bytes(&self.payload_data).map(|p| crate::util::plist_to_json(&p)))
            .ok()
    }

    pub fn payload_selector(&self) -> Option<String> {
        match self.payload_json()? {
            Json::String(s) => Some(s),
            _ => None,
        }
    }
}

pub struct DtxConnection {
    conn: TcpConn,
    next_id: u32,
}

impl DtxConnection {
    pub async fn connect_rsd(rsd: &Rsd) -> Result<Self> {
        let svc = rsd
            .start_lockdown_service("com.apple.instruments.dtservicehub")
            .await?;
        let mut c = DtxConnection {
            conn: svc.into_inner(),
            next_id: 1,
        };
        c.handshake().await?;
        Ok(c)
    }

    async fn write_exact(&mut self, data: &[u8]) -> Result<()> {
        self.conn.write_all(data).await
    }

    async fn read_exact(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        self.conn.read_exact(&mut buf).await?;
        Ok(buf)
    }

    fn build_frame(
        identifier: u32,
        conversation_index: u32,
        channel_code: i32,
        flags: u32,
        msg_type: u8,
        aux: &[u8],
        payload: &[u8],
    ) -> Vec<u8> {
        let body_size = PAYLOAD_HEADER_SIZE + aux.len() + payload.len();
        let mut out = Vec::with_capacity(FRAG_HEADER_SIZE + body_size);
        push_u32(&mut out, DTX_MAGIC);
        push_u32(&mut out, FRAG_HEADER_SIZE as u32);
        out.extend_from_slice(&0u16.to_le_bytes()); // index
        out.extend_from_slice(&1u16.to_le_bytes()); // count
        push_u32(&mut out, body_size as u32);
        push_u32(&mut out, identifier);
        push_u32(&mut out, conversation_index);
        out.extend_from_slice(&channel_code.to_le_bytes());
        push_u32(&mut out, flags);
        // payload header
        out.push(msg_type);
        out.push(0);
        out.push(0);
        out.push(0);
        push_u32(&mut out, aux.len() as u32);
        push_u32(&mut out, (aux.len() + payload.len()) as u32);
        push_u32(&mut out, 0);
        out.extend_from_slice(aux);
        out.extend_from_slice(payload);
        out
    }

    fn next(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    async fn send_raw(
        &mut self,
        msg_type: u8,
        channel_code: i32,
        aux: &[u8],
        payload: &[u8],
        expects_reply: bool,
    ) -> Result<u32> {
        let id = self.next();
        let flags = if expects_reply { FLAG_EXPECTS_REPLY } else { 0 };
        let frame = Self::build_frame(
            id,
            0,
            channel_code,
            flags,
            msg_type,
            aux,
            payload,
        );
        self.write_exact(&frame).await?;
        Ok(id)
    }

    async fn recv_message(&mut self) -> Result<DtxMessage> {
        let mut assembled: Option<(Vec<u8>, usize, DtxMessage)> = None;
        loop {
            let head = self.read_exact(FRAG_HEADER_SIZE).await?;
            let magic = u32::from_le_bytes(head[0..4].try_into().unwrap());
            if magic != DTX_MAGIC {
                return Err(Error(format!("DTX 魔数错误: {magic:#x}")));
            }
            let header_size = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
            let index = u16::from_le_bytes(head[8..10].try_into().unwrap());
            let count = u16::from_le_bytes(head[10..12].try_into().unwrap());
            let data_size = u32::from_le_bytes(head[12..16].try_into().unwrap()) as usize;
            let identifier = u32::from_le_bytes(head[16..20].try_into().unwrap());
            let conversation_index = u32::from_le_bytes(head[20..24].try_into().unwrap());
            let channel_code = i32::from_le_bytes(head[24..28].try_into().unwrap());
            let _flags = u32::from_le_bytes(head[28..32].try_into().unwrap());
            if header_size > FRAG_HEADER_SIZE {
                let _ = self.read_exact(header_size - FRAG_HEADER_SIZE).await?;
            }
            if data_size > MAX_MESSAGE_SIZE {
                return Err(Error(format!("DTX 分片过大: {data_size}")));
            }
            let empty_first = index == 0 && count > 1;
            let body = if empty_first {
                Vec::new()
            } else {
                self.read_exact(data_size).await?
            };
            if count == 1 {
                let m = parse_payload(identifier, conversation_index, channel_code, &body)?;
                return Ok(m);
            }
            if index == 0 {
                if data_size > MAX_MESSAGE_SIZE {
                    return Err(Error("DTX 多分片消息声明尺寸过大".into()));
                }
                assembled = Some((
                    vec![0u8; data_size],
                    0,
                    DtxMessage {
                        msg_type: 0,
                        identifier,
                        conversation_index,
                        channel_code,
                        aux_data: Vec::new(),
                        payload_data: Vec::new(),
                    },
                ));
                continue;
            }
            let Some((buf, filled, meta)) = assembled.as_mut() else {
                continue;
            };
            let end = *filled + body.len();
            if end > buf.len() {
                return Err(Error("DTX 分片超出声明大小".into()));
            }
            buf[*filled..end].copy_from_slice(&body);
            *filled += body.len();
            // 注意: count 较大时 u16 计数仍够（单条消息 <=128MiB，分片数远小于 65535 字节填充计数上限).
            // 这里用字节数判断是否收满更稳妥，改为在下面通过 buf 填满判断。
            if *filled >= buf.len() {
                let b = std::mem::take(buf);
                let m = parse_payload(
                    meta.identifier,
                    meta.conversation_index,
                    meta.channel_code,
                    &b,
                )?;
                return Ok(m);
            }
        }
    }

    async fn handshake(&mut self) -> Result<()> {
        let caps = json!({
            "com.apple.private.DTXBlockCompression": 0,
            "com.apple.private.DTXConnection": 1,
            "com.apple.instruments.client.processcontrol.capability.terminationCallback": 1,
        });
        let payload = nskeyed_archive(&Json::String(
            "_notifyOfPublishedCapabilities:".into(),
        ))?;
        let aux = build_aux(&[Arg::Archived(caps)])?;
        self.send_raw(MSG_DISPATCH, 0, &aux, &payload, false).await?;
        // 等待对端 capability 通知（或直接收到本端请求通道的回复之前的所有控制消息）
        for _ in 0..8 {
            let msg = self.recv_message().await?;
            if msg.msg_type == MSG_DISPATCH
                && msg.payload_selector().as_deref() == Some("_notifyOfPublishedCapabilities:")
            {
                return Ok(());
            }
            if msg.msg_type == MSG_ERROR {
                return Err(Error("DTX 握手失败: 设备返回 ERROR".into()));
            }
        }
        Err(Error("DTX 能力握手超时（未收到设备 capabilities 通知）".into()))
    }

    pub async fn request_channel(&mut self, code: i32, identifier: &str) -> Result<()> {
        let payload = nskeyed_archive(&Json::String("_requestChannelWithCode:identifier:".into()))?;
        let aux = build_aux(&[
            Arg::Int32(code),
            Arg::Archived(Json::String(identifier.to_string())),
        ])?;
        let id = self
            .send_raw(MSG_DISPATCH, 0, &aux, &payload, true)
            .await?;
        let reply = self.wait_reply(id).await?;
        match reply.msg_type {
            MSG_OK | MSG_OBJECT => Ok(()),
            MSG_ERROR => Err(Error(format!(
                "请求 DTX 通道 {code} ({identifier}) 失败: {:?}",
                reply.payload_json()
            ))),
            other => Err(Error(format!("请求 DTX 通道返回未知消息类型 {other}"))),
        }
    }

    async fn wait_reply(&mut self, id: u32) -> Result<DtxMessage> {
        for _ in 0..256 {
            let msg = self.recv_message().await?;
            if msg.identifier == id && msg.conversation_index % 2 == 1 {
                return Ok(msg);
            }
            // 忽略设备主动推送的通知或其它通道消息
        }
        Err(Error(format!("DTX 等待消息 {id} 的回复超时")))
    }

    /// 在指定通道上调用 selector；返回 OBJECT 负载（JSON），OK 返回 None。
    pub async fn invoke(&mut self, channel: i32, selector: &str, args: &[Arg]) -> Result<Option<Json>> {
        let payload = nskeyed_archive(&Json::String(selector.to_string()))?;
        let aux = build_aux(args)?;
        let id = self
            .send_raw(MSG_DISPATCH, channel, &aux, &payload, true)
            .await?;
        let reply = self.wait_reply(id).await?;
        match reply.msg_type {
            MSG_OK => Ok(None),
            MSG_OBJECT => Ok(Some(reply.payload_json().unwrap_or(Json::Null))),
            MSG_ERROR => {
                let err = reply.payload_json().unwrap_or(Json::Null);
                Err(Error(format!("DTX 调用 {selector} 失败: {err}")))
            }
            other => Err(Error(format!(
                "DTX 调用 {selector} 返回未知消息类型 {other}"
            ))),
        }
    }
}

fn parse_payload(
    identifier: u32,
    conversation_index: u32,
    channel_code: i32,
    body: &[u8],
) -> Result<DtxMessage> {
    if body.len() < PAYLOAD_HEADER_SIZE {
        return Err(Error("DTX 消息体小于 payload 头".into()));
    }
    let msg_type = body[0];
    let aux_size = u32::from_le_bytes(body[4..8].try_into().unwrap()) as usize;
    let total_size = u32::from_le_bytes(body[8..12].try_into().unwrap()) as usize;
    if PAYLOAD_HEADER_SIZE + total_size > body.len() || aux_size > total_size {
        return Err(Error("DTX payload 尺寸不一致".into()));
    }
    let aux_start = PAYLOAD_HEADER_SIZE;
    let aux_end = aux_start + aux_size;
    let payload_end = PAYLOAD_HEADER_SIZE + total_size;
    Ok(DtxMessage {
        msg_type,
        identifier,
        conversation_index,
        channel_code,
        aux_data: body[aux_start..aux_end].to_vec(),
        payload_data: body[aux_end..payload_end].to_vec(),
    })
}

pub fn json_as_i64(v: &Json) -> Option<i64> {
    match v {
        Json::Number(n) => n.as_i64(),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn json_as_bool(v: &Json) -> Option<bool> {
    match v {
        Json::Bool(b) => Some(*b),
        Json::Number(n) => n.as_i64().map(|x| x != 0),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_roundtrip_primitives() {
        for v in [
            json!("hello"),
            json!(12345),
            json!(-7),
            json!(true),
            json!(1.5),
            json!({"a": 1, "b": [true, "x", {"k": "v"}], "c": null}),
            json!(["x", 5, {"z": []}]),
        ] {
            let data = nskeyed_archive(&v).unwrap();
            let back = nskeyed_unarchive(&data).unwrap();
            assert_eq!(back, v, "roundtrip mismatch for {v}");
        }
    }

    #[test]
    fn archive_root_is_uid1() {
        let data = nskeyed_archive(&json!({"a": 1, "b": "x"})).unwrap();
        let pl = plist_from_bytes(&data).unwrap();
        let d = pl.as_dictionary().unwrap();
        let objs = d.get("$objects").unwrap().as_array().unwrap();
        let root_uid = d
            .get("$top")
            .unwrap()
            .as_dictionary()
            .unwrap()
            .get("root")
            .unwrap()
            .as_uid()
            .unwrap()
            .get();
        assert_eq!(root_uid, 1);
        assert!(objs[1].as_dictionary().unwrap().contains_key("NS.keys"));
        // 键/值均为 UID 且指向有效对象
        let keys = objs[1].as_dictionary().unwrap().get("NS.keys").unwrap().as_array().unwrap();
        for k in keys {
            let idx = k.as_uid().unwrap().get() as usize;
            assert!(idx < objs.len());
            assert!(objs[idx].as_string().is_some());
        }
    }

    #[test]
    fn aux_encoding_layout() {
        let aux = build_aux(&[Arg::Int32(7), Arg::Archived(json!("com.x"))]).unwrap();
        assert_eq!(u32::from_le_bytes(aux[0..4].try_into().unwrap()), 0x1F0);
        assert_eq!(u64::from_le_bytes(aux[8..16].try_into().unwrap()) as usize, aux.len() - 16);
        assert_eq!(u32::from_le_bytes(aux[16..20].try_into().unwrap()), 10); // PNULL key
        assert_eq!(u32::from_le_bytes(aux[20..24].try_into().unwrap()), 3); // PInt32
        assert_eq!(i32::from_le_bytes(aux[24..28].try_into().unwrap()), 7);
        assert!(build_aux(&[]).unwrap().is_empty());
    }

    #[test]
    fn decode_bpylist2_sample() {
        // 由 bpylist2.archiver.archive({"a": 1, "b": [True, "x"]}) 生成的归档结构
        let mut d = Dictionary::new();
        d.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
        d.insert("$version".into(), Value::Integer(100000.into()));
        let mut top = Dictionary::new();
        top.insert("root".into(), Value::Uid(Uid::new(1u64)));
        d.insert("$top".into(), Value::Dictionary(top));
        d.insert(
            "$objects".into(),
            Value::Array(vec![
                Value::String("$null".into()),
                Value::Dictionary({
                    let mut x = Dictionary::new();
                    x.insert("$class".into(), Value::Uid(Uid::new(2u64)));
                    x.insert(
                        "NS.keys".into(),
                        Value::Array(vec![Value::Uid(Uid::new(3u64)), Value::Uid(Uid::new(5u64))]),
                    );
                    x.insert(
                        "NS.objects".into(),
                        Value::Array(vec![Value::Uid(Uid::new(4u64)), Value::Uid(Uid::new(6u64))]),
                    );
                    x
                }),
                Value::Dictionary({
                    let mut x = Dictionary::new();
                    x.insert("$classname".into(), Value::String("NSDictionary".into()));
                    x
                }),
                Value::String("a".into()),
                Value::Integer(1.into()),
                Value::String("b".into()),
                Value::Dictionary({
                    let mut x = Dictionary::new();
                    x.insert("$class".into(), Value::Uid(Uid::new(7u64)));
                    x.insert(
                        "NS.objects".into(),
                        Value::Array(vec![Value::Uid(Uid::new(8u64)), Value::Uid(Uid::new(9u64))]),
                    );
                    x
                }),
                Value::Dictionary({
                    let mut x = Dictionary::new();
                    x.insert("$classname".into(), Value::String("NSArray".into()));
                    x
                }),
                Value::Boolean(true),
                Value::String("x".into()),
            ]),
        );
        let bytes = plist_to_binary(&Value::Dictionary(d)).unwrap();
        let v = nskeyed_unarchive(&bytes).unwrap();
        assert_eq!(v, json!({"a": 1, "b": [true, "x"]}));
    }
}
