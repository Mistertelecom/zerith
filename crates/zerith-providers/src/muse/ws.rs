//! A small blocking WebSocket client (RFC 6455): enough for one binary
//! conversation with Hatch over TLS, and for Chrome DevTools over loopback.
//!
//! The tree has no WebSocket crate (the browser tool hand-rolls its own over
//! plain TCP), so this one is hand-rolled too, over any stream: `rustls` for
//! `wss://`, a bare `TcpStream` for `ws://127.0.0.1`. Reads go through an
//! internal buffer, so a read timeout in the middle of a frame loses nothing:
//! [`WebSocket::poll`] just answers `None` and the next call resumes.

use base64::Engine as _;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Hard cap on one message: a peer cannot make us buffer without bound.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;

pub trait Socket: Read + Write + Send {
    fn set_timeout(&mut self, t: Option<Duration>) -> io::Result<()>;
    fn shutdown(&mut self) {}
}

impl Socket for TcpStream {
    fn set_timeout(&mut self, t: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(t)
    }
    fn shutdown(&mut self) {
        let _ = TcpStream::shutdown(self, std::net::Shutdown::Both);
    }
}

pub type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

impl Socket for TlsStream {
    fn set_timeout(&mut self, t: Option<Duration>) -> io::Result<()> {
        self.sock.set_read_timeout(t)
    }
    fn shutdown(&mut self) {
        self.conn.send_close_notify();
        let _ = self.conn.complete_io(&mut self.sock);
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

pub enum WsError {
    Io(io::Error),
    /// The server answered the upgrade with something other than 101.
    Handshake {
        status: u16,
        body: String,
    },
    Protocol(String),
    Closed(Option<u16>, String),
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsError::Io(e) => write!(f, "websocket: {e}"),
            WsError::Handshake { status, body } => {
                write!(f, "websocket recusado (http {status}): {body}")
            }
            WsError::Protocol(m) => write!(f, "websocket: {m}"),
            WsError::Closed(code, reason) => match code {
                Some(c) => write!(f, "websocket fechado pelo servidor ({c}) {reason}"),
                None => write!(f, "websocket fechado pelo servidor"),
            },
        }
    }
}

/// A refused upgrade carries the server's body, which may echo a token from
/// the URL: `{:?}` shows the masked text, never the raw fields.
impl std::fmt::Debug for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WsError({})", super::redact(&self.to_string()))
    }
}

impl From<io::Error> for WsError {
    fn from(e: io::Error) -> Self {
        WsError::Io(e)
    }
}

pub type WsResult<T> = std::result::Result<T, WsError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Binary(Vec<u8>),
    Text(String),
}

pub struct WebSocket<S: Socket> {
    s: S,
    buf: Vec<u8>,
    fragment: Option<(u8, Vec<u8>)>,
    closed: bool,
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn accept_key(key: &str) -> String {
    let d = ring::digest::digest(
        &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    );
    base64::engine::general_purpose::STANDARD.encode(d.as_ref())
}

/// Opens a TLS connection with the webpki roots `ureq` already ships, ALPN
/// `http/1.1` (the upgrade is HTTP/1.1, like the browser's).
pub fn tls_connect(host: &str, port: u16, timeout: Duration) -> io::Result<TlsStream> {
    use std::net::ToSocketAddrs;
    // Every address in turn, IPv4 first: an IPv6 address that resolves but
    // does not route would otherwise cost the whole timeout and then fail.
    let mut addrs: Vec<_> = (host, port).to_socket_addrs()?.collect();
    addrs.sort_by_key(|a| a.is_ipv6());
    let per_try = if addrs.len() > 1 {
        (timeout / 2).max(Duration::from_secs(3))
    } else {
        timeout
    };
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{host} sem endereço"));
    let mut sock = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, per_try) {
            Ok(s) => {
                sock = Some(s);
                break;
            }
            Err(e) => last = e,
        }
    }
    let sock = sock.ok_or(last)?;
    sock.set_nodelay(true)?;
    sock.set_read_timeout(Some(timeout))?;
    sock.set_write_timeout(Some(timeout))?;
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let conn = rustls::ClientConnection::new(Arc::new(cfg), name).map_err(io::Error::other)?;
    let mut tls = rustls::StreamOwned::new(conn, sock);
    // drive the handshake now, so a certificate problem surfaces here
    while tls.conn.is_handshaking() {
        tls.conn.complete_io(&mut tls.sock)?;
    }
    Ok(tls)
}

impl<S: Socket> WebSocket<S> {
    /// Client upgrade on an open stream. `headers` go out verbatim (Origin,
    /// User-Agent, client hints...). A non-101 answer comes back as
    /// `Handshake` with the start of the body, so a 401/403 can be explained.
    pub fn connect(
        mut s: S,
        host: &str,
        path_and_query: &str,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> WsResult<Self> {
        let key = base64::engine::general_purpose::STANDARD.encode(super::noise::random::<16>());
        let mut req = format!(
            "GET {path_and_query} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
        );
        for (k, v) in headers {
            if v.contains(['\r', '\n']) {
                return Err(WsError::Protocol(format!("cabeçalho {k} inválido")));
            }
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes())?;
        s.flush()?;

        let deadline = Instant::now() + timeout;
        s.set_timeout(Some(Duration::from_millis(500)))?;
        let mut raw = Vec::new();
        let head_end = loop {
            if let Some(i) = find(&raw, b"\r\n\r\n") {
                break i + 4;
            }
            if raw.len() > 64 * 1024 {
                return Err(WsError::Protocol(
                    "cabeçalho de resposta grande demais".into(),
                ));
            }
            if Instant::now() > deadline {
                return Err(WsError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "sem resposta ao upgrade",
                )));
            }
            let mut chunk = [0u8; 4096];
            match s.read(&mut chunk) {
                Ok(0) => {
                    return Err(WsError::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "conexão fechada durante o upgrade",
                    )))
                }
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
                Err(e) if is_timeout(&e) => continue,
                Err(e) => return Err(e.into()),
            }
        };
        let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
        let status: u16 = head
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        if status != 101 {
            let mut body = raw[head_end..].to_vec();
            let until = Instant::now() + Duration::from_millis(1500);
            while body.len() < 2048 && Instant::now() < until {
                let mut chunk = [0u8; 2048];
                match s.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                    Err(e) if is_timeout(&e) => break,
                    Err(_) => break,
                }
            }
            body.truncate(2048);
            return Err(WsError::Handshake {
                status,
                body: String::from_utf8_lossy(&body).trim().to_string(),
            });
        }
        let want = accept_key(&key);
        let got = head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("sec-websocket-accept")
                .then(|| v.trim().to_string())
        });
        if got.as_deref() != Some(want.as_str()) {
            return Err(WsError::Protocol("Sec-WebSocket-Accept não confere".into()));
        }
        Ok(Self {
            s,
            buf: raw[head_end..].to_vec(),
            fragment: None,
            closed: false,
        })
    }

    pub fn send_binary(&mut self, payload: &[u8]) -> WsResult<()> {
        self.send_frame(0x2, payload)
    }

    pub fn send_text(&mut self, text: &str) -> WsResult<()> {
        self.send_frame(0x1, text.as_bytes())
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> WsResult<()> {
        if self.closed {
            return Err(WsError::Closed(None, String::new()));
        }
        let frame = encode_frame(opcode, payload, Some(super::noise::random::<4>()));
        self.s.write_all(&frame)?;
        self.s.flush()?;
        Ok(())
    }

    /// The next whole message, or `None` if nothing complete arrived within
    /// `timeout`. Pings are answered here; a close frame ends the socket.
    pub fn poll(&mut self, timeout: Duration) -> WsResult<Option<Message>> {
        if self.closed {
            return Err(WsError::Closed(None, String::new()));
        }
        let deadline = Instant::now() + timeout;
        loop {
            while let Some((fin, opcode, payload, used)) = parse_frame(&self.buf)? {
                self.buf.drain(..used);
                if let Some(m) = self.handle(fin, opcode, payload)? {
                    return Ok(Some(m));
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.s
                .set_timeout(Some(left.max(Duration::from_millis(1))))?;
            let mut chunk = [0u8; 16 * 1024];
            match self.s.read(&mut chunk) {
                Ok(0) => {
                    self.closed = true;
                    return Err(WsError::Closed(None, String::new()));
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if is_timeout(&e) => return Ok(None),
                Err(e) => {
                    self.closed = true;
                    return Err(e.into());
                }
            }
        }
    }

    fn handle(&mut self, fin: bool, opcode: u8, payload: Vec<u8>) -> WsResult<Option<Message>> {
        match opcode {
            0x8 => {
                self.closed = true;
                let code =
                    (payload.len() >= 2).then(|| u16::from_be_bytes([payload[0], payload[1]]));
                let reason = String::from_utf8_lossy(payload.get(2..).unwrap_or(&[])).into_owned();
                let _ = self.s.write_all(&encode_frame(
                    0x8,
                    &payload[..payload.len().min(2)],
                    Some([0; 4]),
                ));
                Err(WsError::Closed(code, reason))
            }
            0x9 => {
                let pong = encode_frame(0xA, &payload, Some(super::noise::random::<4>()));
                self.s.write_all(&pong)?;
                self.s.flush()?;
                Ok(None)
            }
            0xA => Ok(None),
            0x0 => {
                let Some((op, mut acc)) = self.fragment.take() else {
                    return Err(WsError::Protocol("continuação sem início".into()));
                };
                acc.extend_from_slice(&payload);
                if acc.len() > MAX_MESSAGE {
                    return Err(WsError::Protocol("mensagem grande demais".into()));
                }
                if fin {
                    Ok(Some(to_message(op, acc)))
                } else {
                    self.fragment = Some((op, acc));
                    Ok(None)
                }
            }
            0x1 | 0x2 => {
                if fin {
                    Ok(Some(to_message(opcode, payload)))
                } else {
                    self.fragment = Some((opcode, payload));
                    Ok(None)
                }
            }
            other => Err(WsError::Protocol(format!("opcode {other} desconhecido"))),
        }
    }

    pub fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.s.write_all(&encode_frame(
                0x8,
                &1000u16.to_be_bytes(),
                Some(super::noise::random::<4>()),
            ));
            let _ = self.s.flush();
        }
        self.s.shutdown();
    }
}

impl<S: Socket> Drop for WebSocket<S> {
    fn drop(&mut self) {
        self.close();
    }
}

fn to_message(opcode: u8, payload: Vec<u8>) -> Message {
    if opcode == 0x1 {
        Message::Text(String::from_utf8_lossy(&payload).into_owned())
    } else {
        Message::Binary(payload)
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn encode_frame(opcode: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    let m = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        n if n < 126 => out.push(m | n as u8),
        n if n <= 0xffff => {
            out.push(m | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(m | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    match mask {
        Some(k) => {
            out.extend_from_slice(&k);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ k[i % 4]));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

/// One frame from the front of `buf`: `(fin, opcode, unmasked payload,
/// bytes used)`, or `None` while it is still incomplete.
#[allow(clippy::type_complexity)]
pub fn parse_frame(buf: &[u8]) -> WsResult<Option<(bool, u8, Vec<u8>, usize)>> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let (len, mut at) = match buf[1] & 0x7f {
        126 => {
            if buf.len() < 4 {
                return Ok(None);
            }
            (u16::from_be_bytes([buf[2], buf[3]]) as usize, 4)
        }
        127 => {
            if buf.len() < 10 {
                return Ok(None);
            }
            let mut b = [0u8; 8];
            b.copy_from_slice(&buf[2..10]);
            let n = u64::from_be_bytes(b);
            if n > MAX_MESSAGE as u64 {
                return Err(WsError::Protocol("quadro grande demais".into()));
            }
            (n as usize, 10)
        }
        n => (n as usize, 2),
    };
    let key = if masked {
        if buf.len() < at + 4 {
            return Ok(None);
        }
        let k = [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]];
        at += 4;
        Some(k)
    } else {
        None
    };
    if buf.len() < at + len {
        return Ok(None);
    }
    let mut payload = buf[at..at + len].to_vec();
    if let Some(k) = key {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= k[i % 4];
        }
    }
    Ok(Some((fin, opcode, payload, at + len)))
}

/// Server side of the upgrade, for the in-process test servers.
#[cfg(test)]
pub fn accept_server(s: &mut TcpStream) -> io::Result<String> {
    let mut raw = Vec::new();
    let mut b = [0u8; 1024];
    while find(&raw, b"\r\n\r\n").is_none() {
        let n = s.read(&mut b)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        raw.extend_from_slice(&b[..n]);
    }
    let head = String::from_utf8_lossy(&raw).into_owned();
    let key = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("sec-websocket-key")
                .then(|| v.trim().to_string())
        })
        .unwrap_or_default();
    write!(
        s,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(&key)
    )?;
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_key_matches_rfc6455() {
        // RFC 6455 §1.3
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn frames_round_trip_at_every_length_encoding() {
        for len in [0usize, 5, 125, 126, 65535, 65536, 70000] {
            let payload: Vec<u8> = (0..len).map(|i| i as u8).collect();
            for mask in [None, Some([1, 2, 3, 4])] {
                let f = encode_frame(0x2, &payload, mask);
                // incomplete prefixes are "not yet", never an error
                assert!(parse_frame(&f[..f.len() - 1]).unwrap().is_none() || len == 0);
                let (fin, op, p, used) = parse_frame(&f).unwrap().unwrap();
                assert!(fin);
                assert_eq!(op, 2);
                assert_eq!(p, payload);
                assert_eq!(used, f.len());
            }
        }
    }

    #[test]
    fn a_client_talks_to_a_loopback_server_with_fragments_and_pings() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let head = accept_server(&mut s).unwrap();
            assert!(head.contains("Origin: https://muse.ai"));
            // a ping, then one message in two fragments, delivered byte by byte
            let mut out = encode_frame(0x9, b"hi", None);
            let mut first = encode_frame(0x2, b"hel", None);
            first[0] &= 0x7f; // not FIN
            out.extend(first);
            out.extend(encode_frame(0x0, b"lo", None));
            for b in out {
                s.write_all(&[b]).unwrap();
                s.flush().unwrap();
            }
            // read the pong and the client's binary message
            let mut buf = Vec::new();
            let mut got = Vec::new();
            while got.len() < 2 {
                let mut b = [0u8; 256];
                let n = s.read(&mut b).unwrap();
                buf.extend_from_slice(&b[..n]);
                while let Some((_, op, p, used)) = parse_frame(&buf).unwrap() {
                    buf.drain(..used);
                    got.push((op, p));
                }
            }
            assert_eq!(got[0], (0xA, b"hi".to_vec()));
            assert_eq!(got[1], (0x2, b"world".to_vec()));
            s.write_all(&encode_frame(0x8, &1000u16.to_be_bytes(), None))
                .unwrap();
        });
        let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut ws = WebSocket::connect(
            tcp,
            "127.0.0.1",
            "/v1/noise?x=1",
            &[("Origin", "https://muse.ai".into())],
            Duration::from_secs(5),
        )
        .unwrap();
        let mut msg = None;
        for _ in 0..100 {
            if let Some(m) = ws.poll(Duration::from_millis(50)).unwrap() {
                msg = Some(m);
                break;
            }
        }
        assert_eq!(msg, Some(Message::Binary(b"hello".to_vec())));
        ws.send_binary(b"world").unwrap();
        let end = loop {
            match ws.poll(Duration::from_millis(200)) {
                Ok(None) => continue,
                other => break other,
            }
        };
        assert!(matches!(end, Err(WsError::Closed(Some(1000), _))));
        server.join().unwrap();
    }

    #[test]
    fn a_refused_upgrade_reports_status_and_body() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut b = [0u8; 1024];
            let _ = s.read(&mut b).unwrap();
            s.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 13\r\n\r\ntoken expired")
                .unwrap();
        });
        let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let err = WebSocket::connect(tcp, "127.0.0.1", "/", &[], Duration::from_secs(5))
            .err()
            .unwrap();
        match err {
            WsError::Handshake { status, body } => {
                assert_eq!(status, 401);
                assert_eq!(body, "token expired");
            }
            other => panic!("{other}"),
        }
        server.join().unwrap();
    }
}
