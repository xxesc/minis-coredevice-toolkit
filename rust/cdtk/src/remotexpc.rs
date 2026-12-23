//! RemoteXPC: minimal HTTP/2 framing + XPC wrapper exchange over a userspace TcpConn.

use std::collections::{HashMap, VecDeque};

use crate::error::{Error, Result};
use crate::net::TcpConn;
use crate::xpc::{self, XpcValue};

const HTTP2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const FT_DATA: u8 = 0;
const FT_HEADERS: u8 = 1;
const FT_RST_STREAM: u8 = 3;
const FT_SETTINGS: u8 = 4;
const FT_PING: u8 = 6;
const FT_GOAWAY: u8 = 7;
const FT_WINDOW_UPDATE: u8 = 8;
const FLAG_ACK: u8 = 0x1;
#[allow(dead_code)]
const FLAG_END_STREAM: u8 = 0x1;
const FLAG_END_HEADERS: u8 = 0x4;
const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 4;
const MAX_OUTBOUND_FRAME: usize = 16384;
const DEFAULT_WINDOW: i64 = 65535;

pub struct RemoteXpc {
    pub conn: TcpConn,
    next_root_id: u64,
    next_reply_id: u64,
    peer_initial_window: i64,
    conn_window: i64,
    stream_windows: HashMap<u32, i64>,
    pending: VecDeque<H2Frame>,
    prev_data: Vec<u8>,
    recv_pending: i64,
}

struct H2Frame {
    typ: u8,
    flags: u8,
    stream_id: u32,
    payload: Vec<u8>,
}

async fn write_frame(conn: &mut TcpConn, typ: u8, flags: u8, stream_id: u32, payload: &[u8]) -> Result<()> {
    let len = payload.len();
    let mut hdr = [0u8; 9];
    hdr[0] = (len >> 16) as u8;
    hdr[1] = (len >> 8) as u8;
    hdr[2] = len as u8;
    hdr[3] = typ;
    hdr[4] = flags;
    hdr[5..9].copy_from_slice(&(stream_id & 0x7fff_ffff).to_be_bytes());
    conn.write_all(&hdr).await?;
    if !payload.is_empty() {
        conn.write_all(payload).await?;
    }
    Ok(())
}

async fn read_frame(conn: &mut TcpConn) -> Result<H2Frame> {
    let mut hdr = [0u8; 9];
    conn.read_exact(&mut hdr).await.map_err(|_| Error("RemoteXPC 连接已断开".into()))?;
    let len = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | hdr[2] as usize;
    if len > 16 * 1024 * 1024 {
        return Err(Error(format!("HTTP/2 帧过大: {len}")));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        conn.read_exact(&mut payload).await?;
    }
    let stream_id = u32::from_be_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) & 0x7fff_ffff;
    Ok(H2Frame { typ: hdr[3], flags: hdr[4], stream_id, payload })
}

impl RemoteXpc {
    pub async fn connect(mut conn: TcpConn) -> Result<RemoteXpc> {
        conn.write_all(HTTP2_PREFACE).await?;
        // SETTINGS: MAX_CONCURRENT_STREAMS=100, INITIAL_WINDOW_SIZE=16MiB
        let mut settings = Vec::with_capacity(12);
        settings.extend_from_slice(&100u16.to_be_bytes());
        settings.extend_from_slice(&(16u32 * 1024 * 1024).to_be_bytes());
        settings.extend_from_slice(&SETTINGS_INITIAL_WINDOW_SIZE.to_be_bytes());
        settings.extend_from_slice(&(16u32 * 1024 * 1024).to_be_bytes());
        write_frame(&mut conn, FT_SETTINGS, 0, 0, &settings).await?;
        let incr = (16u32 * 1024 * 1024 - 65535).to_be_bytes();
        write_frame(&mut conn, FT_WINDOW_UPDATE, 0, 0, &incr).await?;
        write_frame(&mut conn, FT_HEADERS, FLAG_END_HEADERS, 1, &[]).await?;

        let mut me = RemoteXpc {
            conn,
            next_root_id: 0,
            next_reply_id: 0,
            peer_initial_window: DEFAULT_WINDOW,
            conn_window: DEFAULT_WINDOW,
            stream_windows: HashMap::new(),
            pending: VecDeque::new(),
            prev_data: Vec::new(),
            recv_pending: 0,
        };

        // Data#1(init): empty dict, msg 0
        me.send_request(&XpcValue::dict(), false).await?;
        // Headers#3 must be seen before Data#1 terminates (0x0201), then INIT_HANDSHAKE on #3
        write_frame(&mut me.conn, FT_HEADERS, FLAG_END_HEADERS, 3, &[]).await?;
        let term = xpc::build_frame(None, 0, 0x0200); // ALWAYS_SET | REPLY = 0x0201
        me.consume_outbound(1, term.len() as i64);
        write_frame(&mut me.conn, FT_DATA, 0, 1, &term).await?;
        let init = xpc::build_frame(None, 0, xpc::FLAG_INIT_HANDSHAKE); // ALWAYS_SET | INIT_HANDSHAKE
        me.consume_outbound(3, init.len() as i64);
        write_frame(&mut me.conn, FT_DATA, 0, 3, &init).await?;
        me.next_reply_id = 1;

        // Wait for the device's SETTINGS frame (record flow-control frames seen before it)
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let fr = tokio::time::timeout_at(deadline, read_frame(&mut me.conn))
                .await
                .map_err(|_| Error("等待设备 SETTINGS 超时（RemoteXPC 握手失败）".into()))??;
            if fr.typ == FT_SETTINGS && fr.flags & FLAG_ACK == 0 {
                me.apply_settings(&fr.payload);
                break;
            }
            if !me.apply_flow_control(&fr) {
                return Err(Error(format!("RemoteXPC 握手期间收到意外帧 type={}", fr.typ)));
            }
        }
        write_frame(&mut me.conn, FT_SETTINGS, FLAG_ACK, 0, &[]).await?;
        Ok(me)
    }

    fn apply_settings(&mut self, payload: &[u8]) {
        let mut i = 0;
        while i + 6 <= payload.len() {
            let id = u16::from_be_bytes([payload[i], payload[i + 1]]);
            let val = u32::from_be_bytes([payload[i + 2], payload[i + 3], payload[i + 4], payload[i + 5]]) as i64;
            if id == SETTINGS_INITIAL_WINDOW_SIZE {
                let delta = val - self.peer_initial_window;
                self.peer_initial_window = val;
                for w in self.stream_windows.values_mut() {
                    *w += delta;
                }
            }
            i += 6;
        }
    }

    /// Returns true if the frame was consumed as a pure flow-control frame.
    fn apply_flow_control(&mut self, fr: &H2Frame) -> bool {
        match fr.typ {
            FT_WINDOW_UPDATE if fr.payload.len() >= 4 => {
                let inc = (u32::from_be_bytes(fr.payload[0..4].try_into().unwrap()) & 0x7fff_ffff) as i64;
                if fr.stream_id == 0 {
                    self.conn_window += inc;
                } else {
                    *self
                        .stream_windows
                        .entry(fr.stream_id)
                        .or_insert(self.peer_initial_window) += inc;
                }
                true
            }
            FT_SETTINGS if fr.flags & FLAG_ACK == 0 => {
                self.apply_settings(&fr.payload);
                true
            }
            _ => false,
        }
    }

    fn consume_outbound(&mut self, stream_id: u32, amount: i64) {
        self.conn_window -= amount;
        *self
            .stream_windows
            .entry(stream_id)
            .or_insert(self.peer_initial_window) -= amount;
    }

    fn outbound_budget(&self, stream_id: u32) -> i64 {
        let sw = *self
            .stream_windows
            .get(&stream_id)
            .unwrap_or(&self.peer_initial_window);
        self.conn_window.min(sw).min(MAX_OUTBOUND_FRAME as i64).max(0)
    }

    async fn send_flow_controlled(&mut self, stream_id: u32, data: &[u8], flags_first: u8, flags_last: u8) -> Result<()> {
        let mut off = 0usize;
        while off < data.len() {
            let mut budget = self.outbound_budget(stream_id);
            while budget == 0 {
                let fr = read_frame(&mut self.conn).await?;
                if fr.typ == FT_GOAWAY {
                    return Err(Error("设备关闭了连接 (GOAWAY)".into()));
                }
                if fr.typ == FT_RST_STREAM {
                    return Err(Error("设备重置了流 (RST_STREAM)".into()));
                }
                self.apply_flow_control(&fr);
                if fr.typ == FT_PING && fr.flags & FLAG_ACK == 0 {
                    write_frame(&mut self.conn, FT_PING, FLAG_ACK, 0, &fr.payload).await?;
                }
                if fr.typ == FT_DATA {
                    self.pending.push_back(fr);
                }
                budget = self.outbound_budget(stream_id);
            }
            let n = ((data.len() - off) as i64).min(budget) as usize;
            let chunk = &data[off..off + n];
            let mut fl = 0u8;
            if off == 0 {
                fl |= flags_first;
            }
            if off + n == data.len() {
                fl |= flags_last;
            }
            self.consume_outbound(stream_id, n as i64);
            write_frame(&mut self.conn, FT_DATA, fl, stream_id, chunk).await?;
            off += n;
        }
        Ok(())
    }

    /// 向 root channel (stream 1) 发送一个 XPC 字典消息。
    pub async fn send_request(&mut self, payload: &XpcValue, wanting_reply: bool) -> Result<()> {
        let extra = if wanting_reply { xpc::FLAG_WANTING_REPLY } else { 0 };
        let frame = xpc::build_frame(Some(payload), self.next_root_id, extra);
        self.send_flow_controlled(1, &frame, 0, 0).await?;
        self.next_root_id = (self.next_root_id + 1) | 1;
        Ok(())
    }

    async fn next_data_frame(&mut self) -> Result<H2Frame> {
        loop {
            if let Some(f) = self.pending.pop_front() {
                return Ok(f);
            }
            let fr = read_frame(&mut self.conn).await?;
            match fr.typ {
                FT_GOAWAY => return Err(Error("设备关闭了连接 (GOAWAY)".into())),
                FT_RST_STREAM => return Err(Error(format!("设备重置了流: stream {}", fr.stream_id))),
                FT_PING if fr.flags & FLAG_ACK == 0 => {
                    write_frame(&mut self.conn, FT_PING, FLAG_ACK, 0, &fr.payload).await?;
                    continue;
                }
                FT_DATA => {
                    if !fr.payload.is_empty() {
                        self.recv_pending += fr.payload.len() as i64;
                        if self.recv_pending >= 1024 * 1024 {
                            let inc = self.recv_pending as u32;
                            self.recv_pending = 0;
                            let b = inc.to_be_bytes();
                            write_frame(&mut self.conn, FT_WINDOW_UPDATE, 0, 0, &b).await?;
                            write_frame(&mut self.conn, FT_WINDOW_UPDATE, 0, fr.stream_id, &b).await?;
                        }
                    }
                    return Ok(fr);
                }
                _ => {
                    self.apply_flow_control(&fr);
                }
            }
        }
    }

    /// 读取下一条完整的、非空字典 XPC 响应。
    pub async fn receive_response(&mut self) -> Result<XpcValue> {
        loop {
            let fr = self.next_data_frame().await?;
            if fr.payload.is_empty() {
                continue;
            }
            self.prev_data.extend_from_slice(&fr.payload);
            if self.prev_data.len() < 24 {
                continue;
            }
            let size = u64::from_le_bytes(self.prev_data[8..16].try_into().unwrap()) as usize;
            if self.prev_data.len() < 24 + size {
                continue;
            }
            let raw = std::mem::take(&mut self.prev_data);
            let parsed = xpc::parse_frame(&raw)?;
            match parsed.payload {
                Some(p) => {
                    // 空字典答复没有内容
                    if let XpcValue::Dictionary(ref d) = p {
                        if d.is_empty() {
                            continue;
                        }
                    }
                    return Ok(p);
                }
                None => continue,
            }
        }
    }

    pub async fn send_receive_request(&mut self, payload: &XpcValue) -> Result<XpcValue> {
        self.send_request(payload, true).await?;
        self.receive_response().await
    }

    pub async fn ping(&mut self) -> Result<()> {
        use rand::RngCore;
        let mut data = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut data);
        write_frame(&mut self.conn, FT_PING, 0, 0, &data).await?;
        loop {
            let fr = read_frame(&mut self.conn).await?;
            if fr.typ == FT_PING && fr.flags & FLAG_ACK != 0 && fr.payload == data {
                return Ok(());
            }
            if fr.typ == FT_GOAWAY {
                return Err(Error("设备关闭了连接 (GOAWAY)".into()));
            }
            if fr.typ == FT_DATA {
                self.pending.push_back(fr);
            }
        }
    }
}