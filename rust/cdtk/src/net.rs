//! Userspace TCP/UDP stack over the CoreDevice IPv6 tunnel, backed by smoltcp.
//!
//! The tunnel gives us raw IPv6 packets; there is no kernel interface. Every outbound TCP
//! connection (RSD HTTP/2, lockdown services, AFC, …) is a smoltcp socket driven by a single
//! net-task. Memory is bounded: per-socket buffers are sized explicitly and the app-side
//! channels are small.

use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::{Duration as SdDuration, Instant as SdInstant};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint, Ipv6Address};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddrV6;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

use crate::error::{Error, Result};

const CHUNK: usize = 16 * 1024;

struct RxTok {
    data: Vec<u8>,
}
impl RxToken for RxTok {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.data)
    }
}

struct TxTok<'a> {
    tx: &'a mut VecDeque<Vec<u8>>,
}
impl TxToken for TxTok<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut buf = vec![0u8; len];
        let r = f(&mut buf);
        self.tx.push_back(buf);
        r
    }
}

struct VirtDev {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
    mtu: usize,
}

impl Device for VirtDev {
    type RxToken<'a> = RxTok;
    type TxToken<'a> = TxTok<'a>;

    fn receive(&mut self, _t: SdInstant) -> Option<(RxTok, TxTok<'_>)> {
        let data = self.rx.pop_front()?;
        let tx = TxTok { tx: &mut self.tx };
        Some((RxTok { data }, tx))
    }

    fn transmit(&mut self, _t: SdInstant) -> Option<TxTok<'_>> {
        Some(TxTok { tx: &mut self.tx })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

pub struct Wire {
    pub id: u64,
    pub rx: mpsc::Receiver<Vec<u8>>,
    pub tx: mpsc::Sender<Vec<u8>>,
}

enum Cmd {
    Connect {
        remote: SocketAddrV6,
        wire_reply: oneshot::Sender<Wire>,
        up_reply: oneshot::Sender<Result<()>>,
    },
    Wake,
    Close(u64),
    BindUdp {
        port: u16,
        reply: oneshot::Sender<Result<()>>,
    },
}

struct Conn {
    handle: SocketHandle,
    to_app: mpsc::Sender<Vec<u8>>,
    from_app: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    pending_off: usize,
    established: bool,
    up_reply: Option<oneshot::Sender<Result<()>>>,
    fin_sent: bool,
    closed: bool,
}

#[derive(Clone)]
pub struct NetStack {
    cmd_tx: mpsc::UnboundedSender<Cmd>,
}

pub struct NetConfig {
    pub local_addr: String,
    pub mtu: usize,
    pub server_addr: String,
}

impl NetStack {
    /// Spawns the net task. Returns the stack handle plus the inbound/outbound packet channels.
    pub fn spawn(
        cfg: NetConfig,
    ) -> Result<(NetStack, mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>)> {
        let local_ip: Ipv6Address = cfg
            .local_addr
            .parse()
            .map_err(|_| Error(format!("无效的隧道本地 IPv6 地址: {}", cfg.local_addr)))?;
        let _: Ipv6Address = cfg
            .server_addr
            .parse()
            .map_err(|_| Error(format!("无效的隧道对端 IPv6 地址: {}", cfg.server_addr)))?;
        let mtu = cfg.mtu.max(1280);

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
        let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(64);

        tokio::spawn(async move {
            let mut dev = VirtDev {
                rx: VecDeque::new(),
                tx: VecDeque::new(),
                mtu,
            };
            let mut icfg = IfaceConfig::new(HardwareAddress::Ip);
            icfg.random_seed = rand::random();
            let t0 = Instant::now();
            let mut iface = Interface::new(icfg, &mut dev, SdInstant::from_millis(0));
            iface.update_ip_addrs(|addrs| {
                let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(local_ip), 64));
            });
            let _ = iface
                .routes_mut()
                .add_default_ipv6_route(Ipv6Address::new(0, 0, 0, 0, 0, 0, 0, 1));
            iface.set_any_ip(true);
            let mut sockets = SocketSet::new(Vec::new());

            let mut conns: HashMap<u64, Conn> = HashMap::new();
            let mut udps: Vec<SocketHandle> = Vec::new();
            let mut next_id: u64 = 1;
            let mut next_port: u16 = 42000;
            let mut alive = true;
            let mut udp_buf = vec![0u8; 4096];

            while alive {
                let has_conns = !conns.is_empty() || !udps.is_empty();
                let tick_ms = if has_conns { 2 } else { 40 };
                tokio::select! {
                    biased;
                    pkt = in_rx.recv() => {
                        match pkt {
                            Some(p) => dev.rx.push_back(p),
                            None => alive = false,
                        }
                    }
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(Cmd::Connect { remote, wire_reply, up_reply }) => {
                                let rx = tcp::SocketBuffer::new(vec![0u8; tcp_rx_buf()]);
                                let tx = tcp::SocketBuffer::new(vec![0u8; tcp_tx_buf()]);
                                let mut socket = tcp::Socket::new(rx, tx);
                                socket.set_nagle_enabled(false);
                                socket.set_timeout(Some(SdDuration::from_secs(30)));
                                socket.set_keep_alive(Some(SdDuration::from_secs(10)));
                                let remote_ep = IpEndpoint {
                                    addr: IpAddress::Ipv6(v6_from_std(remote.ip())),
                                    port: remote.port(),
                                };
                                let mut ok = false;
                                let mut last_err = Error("tcp connect failed".into());
                                for _ in 0..128 {
                                    let port = next_port;
                                    next_port = if next_port >= 60000 { 42000 } else { next_port + 1 };
                                    let busy = conns.values().any(|c| {
                                        sockets
                                            .get::<tcp::Socket>(c.handle)
                                            .local_endpoint()
                                            .map(|e| e.port == port)
                                            .unwrap_or(false)
                                    });
                                    if busy {
                                        continue;
                                    }
                                    let le = IpListenEndpoint { addr: Some(IpAddress::Ipv6(local_ip)), port };
                                    match socket.connect(iface.context(), remote_ep, le) {
                                        Ok(()) => { ok = true; break; }
                                        Err(e) => { last_err = Error(format!("tcp connect: {e:?}")); }
                                    }
                                }
                                if !ok {
                                    let _ = up_reply.send(Err(last_err));
                                    continue;
                                }
                                let handle = sockets.add(socket);
                                let id = next_id;
                                next_id += 1;
                                let (to_app, to_app_rx) = mpsc::channel::<Vec<u8>>(8);
                                let (from_app_tx, from_app_rx) = mpsc::channel::<Vec<u8>>(4);
                                conns.insert(id, Conn {
                                    handle,
                                    to_app,
                                    from_app: from_app_rx,
                                    pending: Vec::new(),
                                    pending_off: 0,
                                    established: false,
                                    up_reply: Some(up_reply),
                                    fin_sent: false,
                                    closed: false,
                                });
                                let _ = wire_reply.send(Wire { id, rx: to_app_rx, tx: from_app_tx });
                            }
                            Some(Cmd::Wake) | None => {}
                            Some(Cmd::Close(id)) => {
                                if let Some(c) = conns.get_mut(&id) {
                                    if !c.closed {
                                        sockets.get_mut::<tcp::Socket>(c.handle).close();
                                        c.fin_sent = true;
                                        c.closed = true;
                                    }
                                }
                            }
                            Some(Cmd::BindUdp { port, reply }) => {
                                let rx = udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 32], vec![0u8; 32 * 1024]);
                                let tx = udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 8], vec![0u8; 4 * 1024]);
                                let mut s = udp::Socket::new(rx, tx);
                                let ep = IpListenEndpoint { addr: Some(IpAddress::Ipv6(local_ip)), port };
                                match s.bind(ep) {
                                    Ok(()) => {
                                        udps.push(sockets.add(s));
                                        let _ = reply.send(Ok(()));
                                    }
                                    Err(e) => { let _ = reply.send(Err(Error(format!("udp bind: {e:?}")))); }
                                }
                            }
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(tick_ms)) => {}
                }

                let now = SdInstant::from_millis(t0.elapsed().as_millis() as i64);
                let _ = iface.poll(now, &mut dev, &mut sockets);

                let mut remove_ids: Vec<u64> = Vec::new();
                let ids: Vec<u64> = conns.keys().copied().collect();
                for id in ids {
                    let Some(c) = conns.get_mut(&id) else { continue };
                    let sock = sockets.get_mut::<tcp::Socket>(c.handle);

                    if !c.established {
                        match sock.state() {
                            tcp::State::Established => {
                                c.established = true;
                                if let Some(r) = c.up_reply.take() {
                                    let _ = r.send(Ok(()));
                                }
                            }
                            tcp::State::Closed | tcp::State::TimeWait | tcp::State::Closing => {
                                if let Some(r) = c.up_reply.take() {
                                    let _ = r.send(Err(Error("tcp connect failed: connection closed".into())));
                                }
                                remove_ids.push(id);
                                continue;
                            }
                            _ => {}
                        }
                    }

                    if c.established {
                        // 应用 -> 网络
                        if c.pending_off >= c.pending.len() {
                            c.pending.clear();
                            c.pending_off = 0;
                            if let Ok(chunk) = c.from_app.try_recv() {
                                c.pending = chunk;
                            }
                        }
                        while c.pending_off < c.pending.len() && sock.may_send() {
                            match sock.send_slice(&c.pending[c.pending_off..]) {
                                Ok(n) if n > 0 => c.pending_off += n,
                                _ => break,
                            }
                        }
                        // 网络 -> 应用（有容量才取，不丢数据）
                        loop {
                            if !sock.may_recv() {
                                break;
                            }
                            let Ok(permit) = c.to_app.try_reserve() else { break };
                            let mut buf = vec![0u8; CHUNK];
                            match sock.recv_slice(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    buf.truncate(n);
                                    permit.send(buf);
                                }
                                Err(_) => break,
                            }
                        }
                        // 应用关闭写端 -> 发 FIN
                        if c.closed && !c.fin_sent && c.pending_off >= c.pending.len() && c.from_app.is_closed() {
                            sock.close();
                            c.fin_sent = true;
                        }
                        if matches!(sock.state(), tcp::State::Closed | tcp::State::TimeWait) {
                            remove_ids.push(id);
                        }
                    }
                }
                for id in remove_ids {
                    if let Some(c) = conns.remove(&id) {
                        if let Some(r) = c.up_reply {
                            let _ = r.send(Err(Error("connection closed".into())));
                        }
                        let _ = sockets.remove(c.handle);
                    }
                }
                for h in &udps {
                    let s = sockets.get_mut::<udp::Socket>(*h);
                    while s.recv_slice(&mut udp_buf).is_ok() {}
                }

                let now = SdInstant::from_millis(t0.elapsed().as_millis() as i64);
                let _ = iface.poll(now, &mut dev, &mut sockets);
                while let Some(pkt) = dev.tx.pop_front() {
                    if out_tx.send(pkt).await.is_err() {
                        alive = false;
                        break;
                    }
                }
            }
        });

        Ok((NetStack { cmd_tx }, in_tx, out_rx))
    }

    pub async fn connect(&self, remote: SocketAddrV6) -> Result<TcpConn> {
        let (wire_tx, wire_rx) = oneshot::channel();
        let (up_tx, up_rx) = oneshot::channel();
        self.cmd_tx
            .send(Cmd::Connect { remote, wire_reply: wire_tx, up_reply: up_tx })
            .map_err(|_| Error("netstack task is closed".into()))?;
        let wire = wire_rx
            .await
            .map_err(|_| Error("netstack dropped wire".into()))?;
        match tokio::time::timeout(Duration::from_secs(15), up_rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => return Err(e),
            Ok(Err(_)) => return Err(Error("netstack dropped connect reply".into())),
            Err(_) => return Err(Error("tcp connect timeout".into())),
        }
        Ok(TcpConn {
            id: wire.id,
            cmd_tx: self.cmd_tx.clone(),
            to_app: wire.rx,
            from_app_tx: Some(wire.tx),
            cur: Vec::new(),
            cur_off: 0,
            eof: false,
        })
    }

    pub async fn bind_udp(&self, port: u16) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(Cmd::BindUdp { port, reply: reply_tx })
            .map_err(|_| Error("netstack task is closed".into()))?;
        reply_rx
            .await
            .map_err(|_| Error("netstack dropped udp reply".into()))?
    }
}

fn v6_from_std(ip: &std::net::Ipv6Addr) -> Ipv6Address {
    let o = ip.octets();
    Ipv6Address::new(
        u16::from_be_bytes([o[0], o[1]]),
        u16::from_be_bytes([o[2], o[3]]),
        u16::from_be_bytes([o[4], o[5]]),
        u16::from_be_bytes([o[6], o[7]]),
        u16::from_be_bytes([o[8], o[9]]),
        u16::from_be_bytes([o[10], o[11]]),
        u16::from_be_bytes([o[12], o[13]]),
        u16::from_be_bytes([o[14], o[15]]),
    )
}

fn tcp_rx_buf() -> usize {
    crate::util::env_int("CDTK_TCP_RX_BUF", 128 * 1024, Some(8 * 1024), Some(4 * 1024 * 1024)) as usize
}
fn tcp_tx_buf() -> usize {
    crate::util::env_int("CDTK_TCP_TX_BUF", 64 * 1024, Some(8 * 1024), Some(4 * 1024 * 1024)) as usize
}

/// 一条经用户态 TCP 栈的流式连接（类似 TcpStream，提供简化读写）。
pub struct TcpConn {
    pub id: u64,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    to_app: mpsc::Receiver<Vec<u8>>,
    from_app_tx: Option<mpsc::Sender<Vec<u8>>>,
    cur: Vec<u8>,
    cur_off: usize,
    eof: bool,
}

impl TcpConn {
    pub async fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.cur_off < self.cur.len() {
                let n = (self.cur.len() - self.cur_off).min(out.len());
                out[..n].copy_from_slice(&self.cur[self.cur_off..self.cur_off + n]);
                self.cur_off += n;
                return Ok(n);
            }
            if self.eof {
                return Ok(0);
            }
            match self.to_app.recv().await {
                Some(chunk) => {
                    self.cur = chunk;
                    self.cur_off = 0;
                }
                None => {
                    self.eof = true;
                    return Ok(0);
                }
            }
        }
    }

    pub async fn read_exact(&mut self, out: &mut [u8]) -> Result<()> {
        let mut done = 0usize;
        while done < out.len() {
            let n = self.read(&mut out[done..]).await?;
            if n == 0 {
                return Err(Error(format!(
                    "early eof: {} bytes read on a total of {} expected bytes",
                    done,
                    out.len()
                )));
            }
            done += n;
        }
        Ok(())
    }

    pub async fn write_all(&mut self, mut data: &[u8]) -> Result<()> {
        let tx = self
            .from_app_tx
            .clone()
            .ok_or_else(|| Error("connection write half closed".into()))?;
        while !data.is_empty() {
            let n = data.len().min(CHUNK);
            tx.send(data[..n].to_vec())
                .await
                .map_err(|_| Error("connection closed while writing".into()))?;
            let _ = self.cmd_tx.send(Cmd::Wake);
            data = &data[n..];
        }
        Ok(())
    }

    pub fn close_write(&mut self) {
        self.from_app_tx = None;
        let _ = self.cmd_tx.send(Cmd::Close(self.id));
    }
}

impl Drop for TcpConn {
    fn drop(&mut self) {
        self.from_app_tx = None;
        let _ = self.cmd_tx.send(Cmd::Wake);
    }
}