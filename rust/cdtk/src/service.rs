//! Lockdown-style service connection: 4-byte LE length-prefixed plists (or raw bytes) over TcpConn.

use crate::error::{Error, Result};
use crate::net::TcpConn;
use crate::util::{plist_from_bytes, plist_to_xml};

pub struct ServiceConn {
    pub conn: TcpConn,
}

impl ServiceConn {
    pub fn new(conn: TcpConn) -> Self {
        ServiceConn { conn }
    }

    pub async fn send_prefixed(&mut self, data: &[u8]) -> Result<()> {
        let mut msg = Vec::with_capacity(4 + data.len());
        msg.extend_from_slice(&(data.len() as u32).to_le_bytes());
        msg.extend_from_slice(data);
        self.conn.write_all(&msg).await
    }

    pub async fn recv_prefixed(&mut self) -> Result<Vec<u8>> {
        let mut lb = [0u8; 4];
        self.conn.read_exact(&mut lb).await?;
        let len = u32::from_le_bytes(lb) as usize;
        if len > 64 * 1024 * 1024 {
            return Err(Error(format!("服务消息过大: {len}")));
        }
        let mut buf = vec![0u8; len];
        self.conn.read_exact(&mut buf).await?;
        Ok(buf)
    }

    pub async fn send_plist(&mut self, v: &plist::Value) -> Result<()> {
        let xml = plist_to_xml(v)?;
        self.send_prefixed(&xml).await
    }

    pub async fn recv_plist(&mut self) -> Result<plist::Value> {
        let raw = self.recv_prefixed().await?;
        plist_from_bytes(&raw)
    }

    pub async fn send_recv_plist(&mut self, v: &plist::Value) -> Result<plist::Value> {
        self.send_plist(v).await?;
        self.recv_plist().await
    }

    pub async fn read_some(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.conn.read(buf).await
    }

    pub fn into_inner(self) -> crate::net::TcpConn {
        self.conn
    }
}
