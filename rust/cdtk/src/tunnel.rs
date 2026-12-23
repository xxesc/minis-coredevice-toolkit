//! CoreDevice TCP tunnel: CDTunnel handshake + framing of raw IPv6 packets over the TLS-PSK stream.

use serde::Deserialize;
use std::pin::Pin;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_openssl::SslStream;

use crate::error::{Error, Result};

const MAGIC: &[u8; 8] = b"CDTunnel";
const REQUESTED_MTU: u16 = 16000;

#[derive(Debug, Deserialize)]
pub struct ClientParameters {
    pub address: String,
    #[serde(default)]
    pub mtu: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelHandshake {
    #[serde(rename = "serverAddress")]
    pub server_address: String,
    #[serde(rename = "serverRSDPort")]
    pub server_rsd_port: u16,
    #[serde(rename = "clientParameters")]
    pub client_parameters: ClientParameters,
}

pub async fn tunnel_handshake(stream: &mut SslStream<TcpStream>) -> Result<TunnelHandshake> {
    let body = serde_json::to_vec(&serde_json::json!({
        "type": "clientHandshakeRequest",
        "mtu": REQUESTED_MTU
    }))?;
    let mut buf = Vec::with_capacity(10 + body.len());
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&(body.len() as u16).to_be_bytes());
    buf.extend_from_slice(&body);
    Pin::new(&mut *stream).write_all(&buf).await?;
    Pin::new(&mut *stream).flush().await?;

    let mut hdr = [0u8; 10];
    Pin::new(&mut *stream).read_exact(&mut hdr).await?;
    if &hdr[..8] != MAGIC {
        crate::bail!("隧道握手响应头异常: {:?}", &hdr[..8]);
    }
    let len = u16::from_be_bytes([hdr[8], hdr[9]]) as usize;
    let mut rbody = vec![0u8; len];
    Pin::new(&mut *stream).read_exact(&mut rbody).await?;
    let hs: TunnelHandshake = serde_json::from_slice(&rbody)
        .map_err(|e| Error(format!("隧道握手响应解析失败: {e}")))?;
    Ok(hs)
}

/// Drives the tunnel: inbound IPv6 packets -> `in_tx`; outbound packets from `out_rx` -> stream.
/// Each outbound packet is written in its own write call (the device is read-boundary sensitive).
pub fn spawn_tunnel_pump(
    stream: SslStream<TcpStream>,
    in_tx: mpsc::Sender<Vec<u8>>,
    mut out_rx: mpsc::Receiver<Vec<u8>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (mut rd, mut wr) = tokio::io::split(stream);
        let reader = tokio::spawn(async move {
            let mut hdr = [0u8; 40];
            loop {
                if rd.read_exact(&mut hdr).await.is_err() {
                    break;
                }
                let plen = u16::from_be_bytes([hdr[4], hdr[5]]) as usize;
                let mut body = vec![0u8; plen];
                if plen > 0 && rd.read_exact(&mut body).await.is_err() {
                    break;
                }
                let mut pkt = Vec::with_capacity(40 + plen);
                pkt.extend_from_slice(&hdr);
                pkt.extend_from_slice(&body);
                if in_tx.send(pkt).await.is_err() {
                    break;
                }
            }
        });
        while let Some(pkt) = out_rx.recv().await {
            if wr.write_all(&pkt).await.is_err() {
                break;
            }
            let _ = wr.flush().await;
        }
        reader.abort();
        let _ = wr.shutdown().await;
    })
}