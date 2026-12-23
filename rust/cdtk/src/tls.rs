//! TLS 1.2 PSK client for the RemotePairing TCP tunnel (replaces cdtk-relay / tls_psk_proxy.js).

use openssl::ssl::{SslConnector, SslMethod, SslVerifyMode, SslVersion};
use std::pin::Pin;
use tokio::net::TcpStream;
use tokio_openssl::SslStream;

use crate::error::{Error, Result};

pub async fn connect_psk(host: &str, port: u16, psk: &[u8]) -> Result<SslStream<TcpStream>> {
    let mut builder = SslConnector::builder(SslMethod::tls_client())?;
    let _ = builder.set_min_proto_version(Some(SslVersion::TLS1_2));
    let _ = builder.set_max_proto_version(Some(SslVersion::TLS1_2));
    let ciphers = "PSK-AES128-GCM-SHA256:PSK-AES256-GCM-SHA384:PSK-CHACHA20-POLY1305:\
PSK-AES128-CBC-SHA256:PSK-AES256-CBC-SHA384:PSK-AES128-CBC-SHA:PSK-AES256-CBC-SHA:PSK";
    builder.set_cipher_list(ciphers)?;
    builder.set_verify(SslVerifyMode::NONE);
    let psk = psk.to_vec();
    builder.set_psk_client_callback(move |_ssl, _hint, identity, psk_buf| {
        identity[0] = 0;
        if psk_buf.len() < psk.len() {
            return Err(openssl::error::ErrorStack::get());
        }
        psk_buf[..psk.len()].copy_from_slice(&psk);
        Ok(psk.len())
    });
    let connector = builder.build();
    let tcp = TcpStream::connect((host, port))
        .await
        .map_err(|e| Error(format!("TLS-PSK socket error ({host}:{port}): {e}")))?;
    let _ = tcp.set_nodelay(true);
    let ssl = connector
        .configure()
        .and_then(|c| c.verify_hostname(false).into_ssl(host))
        .map_err(|e| Error(format!("tls setup: {e}")))?;
    let mut stream = SslStream::new(ssl, tcp).map_err(|e| Error(format!("tls: {e}")))?;
    Pin::new(&mut stream)
        .connect()
        .await
        .map_err(|e| Error(format!("TLS-PSK handshake failed: {e}")))?;
    Ok(stream)
}