//! RemoteXPC wire format: XpcWrapper frame + recursive XPC object encoding.

use crate::error::{Error, Result};
use crate::util::b64_encode;
use serde_json::{Map, Number, Value as Json};

pub const WRAPPER_MAGIC: u32 = 0x29B0_0B92;
pub const PAYLOAD_MAGIC: u32 = 0x4213_3742;
pub const PAYLOAD_VERSION: u32 = 5;

pub const FLAG_ALWAYS_SET: u32 = 0x0000_0001;
pub const FLAG_DATA_PRESENT: u32 = 0x0000_0100;
pub const FLAG_WANTING_REPLY: u32 = 0x0001_0000;
pub const FLAG_REPLY: u32 = 0x0002_0000;
pub const FLAG_INIT_HANDSHAKE: u32 = 0x0040_0000;

const T_NULL: u32 = 0x1000;
const T_BOOL: u32 = 0x2000;
const T_INT64: u32 = 0x3000;
const T_UINT64: u32 = 0x4000;
const T_DOUBLE: u32 = 0x5000;
const T_DATE: u32 = 0x7000;
const T_DATA: u32 = 0x8000;
const T_STRING: u32 = 0x9000;
const T_UUID: u32 = 0xA000;
const T_ARRAY: u32 = 0xE000;
const T_DICT: u32 = 0xF000;
const T_FILE_TRANSFER: u32 = 0x1A000;

#[derive(Debug, Clone)]
pub enum XpcValue {
    Null,
    Bool(bool),
    Int64(i64),
    UInt64(u64),
    Double(f64),
    Date(i64),
    Data(Vec<u8>),
    String(String),
    Uuid([u8; 16]),
    Array(Vec<XpcValue>),
    Dictionary(Vec<(String, XpcValue)>),
    FileTransfer { msg_id: u64, size: u64 },
    Raw(u32),
}

impl XpcValue {
    pub fn dict() -> Self {
        XpcValue::Dictionary(Vec::new())
    }
    pub fn insert(&mut self, k: &str, v: XpcValue) {
        if let XpcValue::Dictionary(d) = self {
            if let Some(e) = d.iter_mut().find(|(key, _)| key == k) {
                e.1 = v;
            } else {
                d.push((k.to_string(), v));
            }
        }
    }
    pub fn get(&self, k: &str) -> Option<&XpcValue> {
        match self {
            XpcValue::Dictionary(d) => d.iter().find(|(key, _)| key == k).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            XpcValue::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            XpcValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            XpcValue::Int64(v) => Some(*v),
            XpcValue::UInt64(v) => i64::try_from(*v).ok(),
            XpcValue::Bool(b) => Some(*b as i64),
            XpcValue::Double(f) => Some(*f as i64),
            XpcValue::Date(n) => Some(*n),
            _ => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            XpcValue::UInt64(v) => Some(*v),
            XpcValue::Int64(v) => u64::try_from(*v).ok(),
            XpcValue::Bool(b) => Some(*b as u64),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            XpcValue::Double(f) => Some(*f),
            XpcValue::Int64(v) => Some(*v as f64),
            XpcValue::UInt64(v) => Some(*v as f64),
            _ => None,
        }
    }
    pub fn as_data(&self) -> Option<&[u8]> {
        match self {
            XpcValue::Data(d) => Some(d),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[XpcValue]> {
        match self {
            XpcValue::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_dict(&self) -> Option<&[(String, XpcValue)]> {
        match self {
            XpcValue::Dictionary(d) => Some(d),
            _ => None,
        }
    }

    pub fn from_json(v: &Json) -> XpcValue {
        match v {
            Json::Null => XpcValue::Null,
            Json::Bool(b) => XpcValue::Bool(*b),
            Json::Number(n) => {
                if let Some(i) = n.as_i64() {
                    if i >= 0 {
                        // Python 侧整数字面量在多处是 XpcInt64Type；默认用 Int64 兼容性最好
                        XpcValue::Int64(i)
                    } else {
                        XpcValue::Int64(i)
                    }
                } else if let Some(u) = n.as_u64() {
                    XpcValue::UInt64(u)
                } else {
                    XpcValue::Double(n.as_f64().unwrap_or(0.0))
                }
            }
            Json::String(s) => XpcValue::String(s.clone()),
            Json::Array(a) => XpcValue::Array(a.iter().map(XpcValue::from_json).collect()),
            Json::Object(m) => XpcValue::Dictionary(
                m.iter()
                    .map(|(k, v)| (k.clone(), XpcValue::from_json(v)))
                    .collect(),
            ),
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            XpcValue::Null | XpcValue::Raw(_) => Json::Null,
            XpcValue::Bool(b) => Json::Bool(*b),
            XpcValue::Int64(i) => Json::Number((*i).into()),
            XpcValue::UInt64(u) => Json::Number((*u).into()),
            XpcValue::Double(f) => Json::Number(Number::from_f64(*f).unwrap_or_else(|| 0.into())),
            XpcValue::Date(ns) => Json::Number((*ns / 1_000_000 / 1000).into()), // unix seconds
            XpcValue::Data(d) => Json::String(b64_encode(d)),
            XpcValue::String(s) => Json::String(s.clone()),
            XpcValue::Uuid(b) => {
                let u = uuid::Uuid::from_bytes(*b);
                Json::String(u.to_string())
            }
            XpcValue::Array(a) => Json::Array(a.iter().map(|v| v.to_json()).collect()),
            XpcValue::Dictionary(d) => {
                let mut m = Map::new();
                for (k, v) in d {
                    m.insert(k.clone(), v.to_json());
                }
                Json::Object(m)
            }
            XpcValue::FileTransfer { size, .. } => {
                let mut m = Map::new();
                m.insert("transfer_size".into(), Json::Number((*size).into()));
                Json::Object(m)
            }
        }
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub fn encode_obj(v: &XpcValue, out: &mut Vec<u8>) {
    match v {
        XpcValue::Null => put_u32(out, T_NULL),
        XpcValue::Bool(b) => {
            put_u32(out, T_BOOL);
            put_u32(out, *b as u32);
        }
        XpcValue::Int64(i) => {
            put_u32(out, T_INT64);
            put_u64(out, *i as u64);
        }
        XpcValue::UInt64(u) => {
            put_u32(out, T_UINT64);
            put_u64(out, *u);
        }
        XpcValue::Double(f) => {
            put_u32(out, T_DOUBLE);
            out.extend_from_slice(&f.to_le_bytes());
        }
        XpcValue::Date(ns) => {
            put_u32(out, T_DATE);
            put_u64(out, *ns as u64);
        }
        XpcValue::Data(d) => {
            put_u32(out, T_DATA);
            let start = out.len();
            put_u32(out, d.len() as u32);
            out.extend_from_slice(d);
            while (out.len() - start) % 4 != 0 {
                out.push(0);
            }
        }
        XpcValue::String(s) => {
            put_u32(out, T_STRING);
            let start = out.len();
            let bytes = s.as_bytes();
            put_u32(out, (bytes.len() + 1) as u32);
            out.extend_from_slice(bytes);
            out.push(0);
            while (out.len() - start) % 4 != 0 {
                out.push(0);
            }
        }
        XpcValue::Uuid(b) => {
            put_u32(out, T_UUID);
            out.extend_from_slice(b);
        }
        XpcValue::Array(items) => {
            put_u32(out, T_ARRAY);
            let mut body = Vec::new();
            put_u32(&mut body, items.len() as u32);
            for item in items {
                encode_obj(item, &mut body);
            }
            put_u32(out, body.len() as u32);
            out.extend_from_slice(&body);
        }
        XpcValue::Dictionary(entries) => {
            put_u32(out, T_DICT);
            let mut body = Vec::new();
            put_u32(&mut body, entries.len() as u32);
            for (k, val) in entries {
                let start = body.len();
                body.extend_from_slice(k.as_bytes());
                body.push(0);
                while (body.len() - start) % 4 != 0 {
                    body.push(0);
                }
                encode_obj(val, &mut body);
            }
            put_u32(out, body.len() as u32);
            out.extend_from_slice(&body);
        }
        XpcValue::FileTransfer { msg_id, size } => {
            put_u32(out, T_FILE_TRANSFER);
            put_u64(out, *msg_id);
            let mut inner = XpcValue::dict();
            inner.insert("s", XpcValue::UInt64(*size));
            encode_obj(&inner, out);
        }
        XpcValue::Raw(t) => put_u32(out, *t),
    }
}

pub struct Reader<'a> {
    pub data: &'a [u8],
    pub off: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data, off: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.off + n > self.data.len() {
            return Err(Error(format!("XPC 数据截断: off={} n={} len={}", self.off, n, self.data.len())));
        }
        let s = &self.data[self.off..self.off + n];
        self.off += n;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
}

pub fn decode_obj(r: &mut Reader) -> Result<XpcValue> {
    let t = r.u32()?;
    match t {
        T_NULL => Ok(XpcValue::Null),
        T_BOOL => Ok(XpcValue::Bool(r.u32()? != 0)),
        T_INT64 => Ok(XpcValue::Int64(r.u64()? as i64)),
        T_UINT64 => Ok(XpcValue::UInt64(r.u64()?)),
        T_DOUBLE => {
            let b = r.take(8)?;
            Ok(XpcValue::Double(f64::from_le_bytes(b.try_into().unwrap())))
        }
        T_DATE => Ok(XpcValue::Date(r.u64()? as i64)),
        T_DATA => {
            let start = r.off;
            let len = r.u32()? as usize;
            let d = r.take(len)?.to_vec();
            while (r.off - start) % 4 != 0 && r.off < r.data.len() {
                r.off += 1;
            }
            Ok(XpcValue::Data(d))
        }
        T_STRING => {
            let start = r.off;
            let len = r.u32()? as usize;
            let raw = r.take(len)?;
            let s = String::from_utf8_lossy(raw.strip_suffix(&[0]).unwrap_or(raw)).to_string();
            while (r.off - start) % 4 != 0 && r.off < r.data.len() {
                r.off += 1;
            }
            Ok(XpcValue::String(s))
        }
        T_UUID => {
            let b = r.take(16)?;
            let mut u = [0u8; 16];
            u.copy_from_slice(b);
            Ok(XpcValue::Uuid(u))
        }
        T_ARRAY => {
            let body_len = r.u32()? as usize;
            let end = r.off + body_len;
            let count = r.u32()? as usize;
            let mut items = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                if r.off >= end {
                    break;
                }
                items.push(decode_obj(r)?);
            }
            r.off = end.min(r.data.len());
            Ok(XpcValue::Array(items))
        }
        T_DICT => {
            let body_len = r.u32()? as usize;
            let end = r.off + body_len;
            let count = r.u32()? as usize;
            let mut entries = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                if r.off >= end {
                    break;
                }
                // key: NUL 结尾字符串，起点按 4 字节对齐补齐
                let start = r.off;
                let mut nul = None;
                for i in r.off..r.data.len() {
                    if r.data[i] == 0 {
                        nul = Some(i);
                        break;
                    }
                }
                let Some(nul) = nul else { return Err(Error("XPC 字典 key 未终止".into())) };
                let key = String::from_utf8_lossy(&r.data[start..nul]).to_string();
                r.off = nul + 1;
                while (r.off - start) % 4 != 0 && r.off < r.data.len() {
                    r.off += 1;
                }
                let val = decode_obj(r)?;
                entries.push((key, val));
            }
            r.off = end.min(r.data.len());
            Ok(XpcValue::Dictionary(entries))
        }
        T_FILE_TRANSFER => {
            let msg_id = r.u64()?;
            let inner = decode_obj(r)?;
            let size = inner
                .get("s")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            Ok(XpcValue::FileTransfer { msg_id, size })
        }
        other => Ok(XpcValue::Raw(other)),
    }
}

/// Builds a full XpcWrapper frame. `payload` is the dict object; `None` omits the payload.
pub fn build_frame(payload: Option<&XpcValue>, message_id: u64, flags_extra: u32) -> Vec<u8> {
    let mut flags = FLAG_ALWAYS_SET | flags_extra;
    let mut body = Vec::new();
    if let Some(p) = payload {
        flags |= FLAG_DATA_PRESENT;
        put_u32(&mut body, PAYLOAD_MAGIC);
        put_u32(&mut body, PAYLOAD_VERSION);
        encode_obj(p, &mut body);
    }
    let mut out = Vec::with_capacity(24 + body.len());
    put_u32(&mut out, WRAPPER_MAGIC);
    put_u32(&mut out, flags);
    put_u64(&mut out, body.len() as u64);
    put_u64(&mut out, message_id);
    out.extend_from_slice(&body);
    out
}

pub struct Frame {
    pub flags: u32,
    pub message_id: u64,
    pub payload: Option<XpcValue>,
    pub payload_raw: Vec<u8>,
}

pub fn parse_frame(data: &[u8]) -> Result<Frame> {
    if data.len() < 24 {
        return Err(Error("XPC 帧头不足 24 字节".into()));
    }
    let magic = u32::from_le_bytes(data[0..4].try_into().unwrap());
    if magic != WRAPPER_MAGIC {
        return Err(Error(format!("XPC wrapper magic 不匹配: {magic:#x}")));
    }
    let flags = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let size = u64::from_le_bytes(data[8..16].try_into().unwrap()) as usize;
    let message_id = u64::from_le_bytes(data[16..24].try_into().unwrap());
    let end = 24usize.saturating_add(size).min(data.len());
    let payload_raw = data[24..end].to_vec();
    let payload = if size >= 8 && payload_raw.len() >= 8 {
        let pm = u32::from_le_bytes(payload_raw[0..4].try_into().unwrap());
        let pv = u32::from_le_bytes(payload_raw[4..8].try_into().unwrap());
        if pm == PAYLOAD_MAGIC && pv == PAYLOAD_VERSION {
            let mut r = Reader::new(&payload_raw[8..]);
            decode_obj(&mut r).ok()
        } else {
            None
        }
    } else {
        None
    };
    Ok(Frame { flags, message_id, payload, payload_raw })
}