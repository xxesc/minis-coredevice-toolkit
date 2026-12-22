//! cdtk-relay: TLS-PSK relay bridge for CDTK.
//!
//! 和 tls_psk_proxy.js 完全相同的协议：
//!   cdtk-relay <host> <port> <unix_sock>
//!   1. 从 stdin 第一行读 PSK（hex），不经过 argv（避免 ps 泄露）
//!   2. 用 TLS 1.2 + PSK 连到 <host>:<port>（就是 iOS 的 remoted）
//!   3. 在 <unix_sock> 上监听，把客户端连接的数据与 TLS 流双向转发（只允许一个客户端）
//!   4. stdout 打印 "READY"；stdin 关闭（父进程退出）时自毁
//!
//! 相比 Node.js 版本：没有 V8/Node 运行时，启动毫秒级、常驻内存几 MB。

use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixListener;
use std::process;
use std::thread;

use openssl::ssl::{ErrorCode, SslConnector, SslMethod, SslStream, SslVerifyMode, SslVersion};

const BUF_SIZE: usize = 32 * 1024;

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 || s.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let b = s.as_bytes();
    for i in (0..b.len()).step_by(2) {
        let hi = (b[i] as char).to_digit(16)?;
        let lo = (b[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 4 {
        eprintln!("Usage: cdtk-relay <host> <port> <unix_sock>");
        process::exit(1);
    }
    let host = args[1].clone();
    let port: u16 = match args[2].parse() {
        Ok(p) => p,
        Err(_) => {
            eprintln!("cdtk-relay: bad port: {}", args[2]);
            process::exit(1);
        }
    };
    let sock_path = args[3].clone();

    // 1. PSK: first line of stdin (hex), never argv.
    let mut line = String::new();
    {
        let stdin = io::stdin();
        let mut r = stdin.lock();
        if r.read_line(&mut line).is_err() || line.trim().is_empty() {
            eprintln!("Error: Empty PSK received via stdin");
            process::exit(1);
        }
    }
    let psk = match decode_hex(&line) {
        Some(v) if !v.is_empty() => v,
        _ => {
            eprintln!("Error parsing PSK");
            process::exit(1);
        }
    };

    // 2. Parent gone (stdin EOF) => exit.
    thread::spawn(|| {
        let stdin = io::stdin();
        let mut h = stdin.lock();
        let mut buf = [0u8; 64];
        loop {
            match h.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        process::exit(0);
    });

    // 3. TLS 1.2 PSK connect.
    let mut builder = match SslConnector::builder(SslMethod::tls_client()) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("TLS ctx error: {e}");
            process::exit(1);
        }
    };
    let _ = builder.set_min_proto_version(Some(SslVersion::TLS1_2));
    let _ = builder.set_max_proto_version(Some(SslVersion::TLS1_2));
    let ciphers = "PSK-AES128-GCM-SHA256:PSK-AES256-GCM-SHA384:PSK-CHACHA20-POLY1305:\
PSK-AES128-CBC-SHA256:PSK-AES256-CBC-SHA384:PSK-AES128-CBC-SHA:PSK-AES256-CBC-SHA:PSK";
    if let Err(e) = builder.set_cipher_list(ciphers) {
        eprintln!("TLS cipher list error: {e}");
        process::exit(1);
    }
    builder.set_verify(SslVerifyMode::NONE);
    let psk_for_cb = psk.clone();
    builder.set_psk_client_callback(move |_ssl, _hint, identity, psk_buf| {
        // identity must be a null-terminated C string; empty identity is fine
        identity[0] = 0;
        if psk_buf.len() < psk_for_cb.len() {
            return Err(openssl::error::ErrorStack::get());
        }
        psk_buf[..psk_for_cb.len()].copy_from_slice(&psk_for_cb);
        Ok(psk_for_cb.len())
    });

    let connector = builder.build();
    let tcp = match TcpStream::connect((host.as_str(), port)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("TLS Socket Error: {e}");
            process::exit(1);
        }
    };
    let _ = tcp.set_nodelay(true);
    let ssl = match connector
        .configure()
        .and_then(|c| c.verify_hostname(false).into_ssl(&host))
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("TLS setup error: {e}");
            process::exit(1);
        }
    };
    let mut tls = match SslStream::new(ssl, tcp) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("TLS Socket Error: {e}");
            process::exit(1);
        }
    };
    if let Err(e) = tls.connect() {
        eprintln!("TLS Socket Error: {e}");
        process::exit(1);
    }

    // 4. Listen on the unix socket (bind BEFORE announcing READY, so the parent
    //    can connect immediately without racing us).
    let _ = fs::remove_file(&sock_path);
    let listener = match UnixListener::bind(&sock_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Relay server error: {e}");
            process::exit(1);
        }
    };
    let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));

    println!("READY");
    let _ = io::stdout().flush();

    // 5. One client only (the relay carries a single stream).
    let (client, _) = match listener.accept() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Relay accept error: {e}");
            process::exit(1);
        }
    };
    let _ = client.set_nonblocking(true);
    let _ = tls.get_ref().set_nonblocking(true);

    relay_loop(&client, &mut tls);
    process::exit(0);
}

/// 单线程 poll 循环：在 unix client 与 TLS 流之间双向转发（都设成非阻塞）。
fn relay_loop(client: &std::os::unix::net::UnixStream, tls: &mut SslStream<TcpStream>) {
    let mut to_tls: Vec<u8> = Vec::new();
    let mut to_client: Vec<u8> = Vec::new();
    let mut client_eof = false;
    let mut tls_eof = false;
    let cfd = client.as_raw_fd();
    let tfd = tls.get_ref().as_raw_fd();

    loop {
        if client_eof && tls_eof && to_tls.is_empty() && to_client.is_empty() {
            break;
        }
        let mut fds = [
            libc::pollfd { fd: cfd, events: 0, revents: 0 },
            libc::pollfd { fd: tfd, events: 0, revents: 0 },
        ];
        if !client_eof && to_tls.len() < BUF_SIZE * 4 {
            fds[0].events |= libc::POLLIN;
        }
        if !to_client.is_empty() {
            fds[0].events |= libc::POLLOUT;
        }
        if !tls_eof && to_client.len() < BUF_SIZE * 4 {
            fds[1].events |= libc::POLLIN;
        }
        if !to_tls.is_empty() {
            fds[1].events |= libc::POLLOUT;
        }
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, 1000) };
        if n < 0 {
            continue;
        }

        // client -> to_tls
        if !client_eof && (fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            let mut buf = [0u8; BUF_SIZE];
            match (&*client).read(&mut buf) {
                Ok(0) => client_eof = true,
                Ok(k) => to_tls.extend_from_slice(&buf[..k]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => client_eof = true,
            }
        }

        // to_tls -> TLS
        while !to_tls.is_empty() && !tls_eof {
            match tls.ssl_write(&to_tls) {
                Ok(k) => {
                    to_tls.drain(..k);
                }
                Err(e) => match e.code() {
                    ErrorCode::WANT_READ | ErrorCode::WANT_WRITE => break,
                    _ => {
                        tls_eof = true;
                        break;
                    }
                },
            }
        }

        // TLS -> to_client (drain everything OpenSSL already has buffered)
        while !tls_eof {
            let mut buf = [0u8; BUF_SIZE];
            match tls.ssl_read(&mut buf) {
                Ok(0) => {
                    tls_eof = true;
                }
                Ok(k) => to_client.extend_from_slice(&buf[..k]),
                Err(e) => match e.code() {
                    ErrorCode::WANT_READ | ErrorCode::WANT_WRITE => break,
                    _ => {
                        tls_eof = true;
                        break;
                    }
                },
            }
        }

        // to_client -> client
        while !to_client.is_empty() {
            match (&*client).write(&to_client) {
                Ok(k) => {
                    to_client.drain(..k);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }
}
