//! Minimal, closed HTTP/1.1 for the local API: one request per connection,
//! headers up to 32 KB, body up to 4 MiB with `Content-Length` (no chunked),
//! read deadline. Same style as `zerith-cli/src/server/http.rs`, plus an SSE
//! head writer for long-lived streams.
//!
//! The local API is unauthenticated (loopback only), so it is also NOT a CORS
//! endpoint: no `Access-Control-Allow-*` headers are emitted and every request
//! carrying a browser `Origin` (or a cross-site `Sec-Fetch-Site`) is refused,
//! as is any `Host` that is not a loopback name (DNS rebinding). Only local
//! processes — the CLI (`pair`/`status`) and the gateway connector — talk to it.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::types::MAX_BODY_BYTES;

pub const MAX_HEADER_BYTES: usize = 32 * 1024;
/// Tempo total para chegar a requisição inteira (cabeçalho + corpo).
pub const READ_DEADLINE: Duration = Duration::from_secs(15);

/// Loopback host names accepted in the `Host` header of local API requests.
/// Anything else is a DNS-rebinding attempt and gets `403`.
fn host_is_loopback(value: &str) -> bool {
    let host = value.trim();
    // Split `name:port` / `[::1]:port` without trusting the port.
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((inside, tail)) => {
                if !(tail.is_empty() || tail.starts_with(':')) {
                    return false;
                }
                inside
            }
            None => return false,
        }
    } else {
        host.split_once(':').map_or(host, |(h, _)| h)
    };
    let name = name.to_ascii_lowercase();
    matches!(name.as_str(), "127.0.0.1" | "localhost" | "::1")
}

/// Guards every request that reaches the local API.
///
/// The API has no authentication because it only listens on loopback; these
/// checks keep the user's browser from becoming a client of it:
/// - `Host` must be a loopback name (`127.0.0.1`, `localhost`, `[::1]`): a
///   rebinding domain resolves to loopback but keeps its own `Host`.
/// - `Origin` is refused outright: this API serves no browser page, so any
///   origin is a third-party page (or a local dev server) trying to call it.
/// - `Sec-Fetch-Site` other than `none`/`same-origin` is refused as well.
/// These checks can stay even if a future version adds its own CORS policy.
pub fn validate_local_request(req: &Request) -> Result<(), HttpError> {
    let Some(host) = req.header("host") else {
        return Err(err(403, "requisição local sem Host"));
    };
    if !host_is_loopback(host) {
        return Err(err(403, "Host não é loopback"));
    }
    if req.header("origin").is_some() {
        return Err(err(403, "origem de navegador recusada na API local"));
    }
    if let Some(site) = req.header("sec-fetch-site") {
        let site = site.trim().to_ascii_lowercase();
        if !(site == "none" || site == "same-origin") {
            return Err(err(403, "requisição entre sites recusada na API local"));
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    /// Names lowercased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// Value of `key` in the query string, percent-decoded (`+` = space).
    pub fn query_param(&self, key: &str) -> Option<String> {
        self.query
            .split('&')
            .filter(|kv| !kv.is_empty())
            .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| crate::util::percent_decode(v))
    }

    /// Parses the body as JSON. An empty body is `null` when `allow_empty`.
    pub fn json(&self) -> Result<Value, String> {
        if self.body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice::<Value>(&self.body).map_err(|e| format!("JSON inválido: {e}"))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct HttpError {
    pub status: u16,
    pub msg: &'static str,
}

fn err(status: u16, msg: &'static str) -> HttpError {
    HttpError { status, msg }
}

/// RFC 9110 token characters (header names and methods).
fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Reads and validates one request. `Err(None)` = the connection dropped or
/// timed out before any byte (nothing to answer); `Err(Some(e))` = answer
/// `e.status`.
pub fn read_request<R: Read>(r: &mut R) -> Result<Request, Option<HttpError>> {
    let deadline = Instant::now() + READ_DEADLINE;
    let mut raw: Vec<u8> = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if raw.len() > MAX_HEADER_BYTES {
            return Err(Some(err(431, "cabeçalhos grandes demais")));
        }
        if Instant::now() > deadline {
            return Err(None);
        }
        match r.read(&mut chunk) {
            Ok(0) if raw.is_empty() => return Err(None),
            Ok(0) => return Err(Some(err(400, "requisição incompleta"))),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(None),
        }
    };
    if head_end > MAX_HEADER_BYTES {
        return Err(Some(err(431, "cabeçalhos grandes demais")));
    }
    let mut body = raw.split_off(head_end + 4);
    let head = std::str::from_utf8(&raw[..head_end])
        .map_err(|_| Some(err(400, "cabeçalho não é UTF-8")))?;
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Some(err(400, "linha de requisição malformada")));
    };
    if method.is_empty() || !method.bytes().all(is_tchar) {
        return Err(Some(err(400, "método inválido")));
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(Some(err(505, "só HTTP/1.1")));
    }
    // `OPTIONS *` (asterisk-form) is allowed; every other target is origin-form.
    if target != "*" && (!target.starts_with('/') || target.bytes().any(|b| b <= b' ' || b == 0x7f))
    {
        return Err(Some(err(400, "alvo inválido")));
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        // obs-fold and whitespace before ':' are classic smuggling vectors.
        let Some((name, value)) = line.split_once(':') else {
            return Err(Some(err(400, "cabeçalho malformado")));
        };
        if name.is_empty() || !name.bytes().all(is_tchar) {
            return Err(Some(err(400, "cabeçalho malformado")));
        }
        if value.bytes().any(|b| (b < b' ' && b != b'\t') || b == 0x7f) {
            return Err(Some(err(400, "cabeçalho malformado")));
        }
        let name = name.to_ascii_lowercase();
        let value = value.trim_matches([' ', '\t']).to_string();
        match name.as_str() {
            "transfer-encoding" => return Err(Some(err(501, "use Content-Length, sem chunked"))),
            "content-length" => {
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Some(err(400, "Content-Length inválido")));
                }
                let n: usize = value
                    .parse()
                    .map_err(|_| Some(err(413, "corpo grande demais")))?;
                if content_length.is_some_and(|old| old != n) {
                    return Err(Some(err(400, "Content-Length duplicado")));
                }
                content_length = Some(n);
            }
            _ => {}
        }
        headers.push((name, value));
    }
    let len = content_length.unwrap_or(0);
    if len > MAX_BODY_BYTES {
        return Err(Some(err(413, "corpo grande demais (máx. 4 MiB)")));
    }
    if body.len() > len {
        // Bytes beyond the body = a pipelined second request: not accepted.
        return Err(Some(err(400, "dados além do Content-Length")));
    }
    while body.len() < len {
        if Instant::now() > deadline {
            return Err(None);
        }
        let want = (len - body.len()).min(chunk.len());
        match r.read(&mut chunk[..want]) {
            Ok(0) => return Err(Some(err(400, "corpo incompleto"))),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(None),
        }
    }
    let (path, query) = if target == "*" {
        ("*", "")
    } else {
        target.split_once('?').unwrap_or((target, ""))
    };
    Ok(Request {
        method: method.to_string(),
        path: path.to_string(),
        query: query.to_string(),
        headers,
        body,
    })
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        _ => "Internal Server Error",
    }
}

/// Writes a complete JSON response (local security headers included) and
/// flushes. The caller closes the connection afterwards.
pub fn write_json<W: Write>(w: &mut W, status: u16, body: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string(body)
        .unwrap_or_else(|_| "{\"error\":\"erro interno\",\"code\":\"internal_error\"}".to_string());
    write!(
        w,
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n{text}",
        reason(status),
        text.len()
    )?;
    w.flush()
}

/// `204 No Content` (empty answers and raw preflights without `Origin`).
pub fn write_empty<W: Write>(w: &mut W, status: u16) -> std::io::Result<()> {
    write!(
        w,
        "HTTP/1.1 {status} {}\r\nContent-Length: 0\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        reason(status)
    )?;
    w.flush()
}

/// Head of an SSE response: the connection stays open and events follow.
pub const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\n\
Content-Type: text/event-stream; charset=utf-8\r\n\
Cache-Control: no-cache\r\n\
Connection: keep-alive\r\n\
X-Accel-Buffering: no\r\n\
X-Content-Type-Options: nosniff\r\n";

/// Writes the SSE response head (status line and contract headers).
pub fn write_sse_head<W: Write>(w: &mut W) -> std::io::Result<()> {
    write!(w, "{SSE_HEAD}\r\n")?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse(raw: &[u8]) -> Result<Request, Option<HttpError>> {
        read_request(&mut Cursor::new(raw.to_vec()))
    }

    fn status(raw: &[u8]) -> u16 {
        parse(raw).unwrap_err().unwrap().status
    }

    #[test]
    fn valid_request_with_body_query_and_headers() {
        let r = parse(
            b"PATCH /v1/sessions/abc?limit=5&query=ol%C3%A1+mundo HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
        )
        .unwrap();
        assert_eq!(
            (r.method.as_str(), r.path.as_str()),
            ("PATCH", "/v1/sessions/abc")
        );
        assert_eq!(r.query_param("limit").as_deref(), Some("5"));
        assert_eq!(r.query_param("query").as_deref(), Some("olá mundo"));
        assert_eq!(r.query_param("missing"), None);
        assert_eq!(r.body, b"{}");
        assert_eq!(r.json().unwrap(), serde_json::json!({}));
    }

    #[test]
    fn options_asterisk_is_accepted() {
        let r = parse(b"OPTIONS * HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str()), ("OPTIONS", "*"));
        let r = parse(b"OPTIONS /v1/sessions HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(
            (r.method.as_str(), r.path.as_str()),
            ("OPTIONS", "/v1/sessions")
        );
    }

    #[test]
    fn header_and_body_limits() {
        let mut big = b"GET / HTTP/1.1\r\nX: ".to_vec();
        big.extend(std::iter::repeat_n(b'a', MAX_HEADER_BYTES + 10));
        big.extend_from_slice(b"\r\n\r\n");
        assert_eq!(status(&big), 431);
        assert_eq!(status(&big[..MAX_HEADER_BYTES + 5]), 431);
        let over = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        assert_eq!(status(over.as_bytes()), 413);
        assert_eq!(
            status(b"POST / HTTP/1.1\r\nContent-Length: 99999999999999999999999\r\n\r\n"),
            413
        );
    }

    #[test]
    fn malformed_requests_are_refused() {
        for raw in [
            &b"GET / HTTP/1.1\r\nsem-dois-pontos\r\n\r\n"[..],
            b"GET / HTTP/1.1\r\nX : y\r\n\r\n",
            b"GET / HTTP/1.1\r\nX: a\r\n continua\r\n\r\n",
            b"GET / HTTP/1.1\r\nContent-Length: -1\r\n\r\n",
            b"GET / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            b"GET  / HTTP/1.1\r\n\r\n",
            b"GET relativo HTTP/1.1\r\n\r\n",
            b"POST / HTTP/1.1\r\nContent-Length: 1\r\n\r\nabGET / HTTP/1.1\r\n\r\n",
            b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab",
        ] {
            assert_eq!(status(raw), 400, "{}", String::from_utf8_lossy(raw));
        }
        assert_eq!(
            status(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"),
            501
        );
        assert_eq!(status(b"GET / HTTP/2\r\n\r\n"), 505);
        assert!(parse(b"").unwrap_err().is_none());
    }

    #[test]
    fn json_response_has_cors_length_and_closes() {
        let mut out = Vec::new();
        write_json(&mut out, 200, &serde_json::json!({"ok": true})).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(s.contains("Content-Type: application/json; charset=utf-8\r\n"));
        assert!(s.contains("Content-Length: 11\r\n"));
        assert!(s.contains("Connection: close"));
        // No CORS: the local API is unauthenticated and must not be readable
        // from a browser page.
        assert!(!s.to_ascii_lowercase().contains("access-control-"), "{s}");
        assert!(s.ends_with("\r\n\r\n{\"ok\":true}"));
    }

    #[test]
    fn empty_and_sse_responses_carry_no_cors() {
        let mut out = Vec::new();
        write_empty(&mut out, 204).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("HTTP/1.1 204 No Content\r\n"));
        assert!(!s.to_ascii_lowercase().contains("access-control-"), "{s}");
        assert!(s.contains("Content-Length: 0"));

        let mut out = Vec::new();
        write_sse_head(&mut out).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(s.contains("Content-Type: text/event-stream; charset=utf-8\r\n"));
        assert!(s.contains("Cache-Control: no-cache\r\n"));
        assert!(s.contains("Connection: keep-alive\r\n"));
        assert!(s.contains("X-Accel-Buffering: no\r\n"));
        assert!(!s.to_ascii_lowercase().contains("access-control-"), "{s}");
        assert!(s.ends_with("\r\n\r\n"));
    }

    #[test]
    fn local_request_guard_accepts_loopback_and_refuses_browsers() {
        let make = |headers: &[(&str, &str)]| Request {
            method: "GET".into(),
            path: "/v1/health".into(),
            query: String::new(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), (*v).to_string()))
                .collect(),
            body: Vec::new(),
        };
        // Loopback hosts pass: localhost, 127.0.0.1, [::1], with or without port.
        for host in [
            "127.0.0.1",
            "127.0.0.1:8787",
            "localhost",
            "LOCALHOST:8787",
            "[::1]",
            "[::1]:8787",
        ] {
            assert!(
                validate_local_request(&make(&[("host", host)])).is_ok(),
                "host legítimo {host} recusado"
            );
        }
        // Loopback host + same-origin/none fetch metadata (typed by the
        // user, e.g. Ctrl+T to 127.0.0.1) still passes the metadata check.
        for site in ["none", "same-origin"] {
            let r = make(&[("host", "127.0.0.1"), ("sec-fetch-site", site)]);
            assert!(validate_local_request(&r).is_ok(), "sec-fetch-site {site}");
        }
        // Missing Host, non-loopback Host, browser Origin and cross-site are 403.
        let cases: Vec<Vec<(&str, &str)>> = vec![
            vec![],
            vec![("host", "evil.example")],
            vec![("host", "127.0.0.1.evil.example:8787")],
            vec![("host", "[::1]evil")],
            vec![("host", "127.0.0.1"), ("origin", "https://evil.example")],
            vec![("host", "127.0.0.1"), ("origin", "null")],
            vec![("host", "127.0.0.1"), ("sec-fetch-site", "cross-site")],
            vec![("host", "127.0.0.1"), ("sec-fetch-site", "same-site")],
        ];
        for headers in cases {
            let e = validate_local_request(&make(&headers)).expect_err(&format!(
                "deveria recusar {headers:?}"
            ));
            assert_eq!(e.status, 403, "{headers:?}");
        }
    }
}
