//! HTTP over Noise: the Hatch VM's little JSON router, reached through one
//! encrypted WebSocket. Port of the request/dispatch half of
//! manishkumar1601/muse-ai-api `src/hatch/client.ts` (MIT), synchronous.
//!
//! Each request is an `ApplicationRequest` on a fresh `stream_id`; answers
//! come back as `response` / `body_chunk` frames on the same id. A long-lived
//! subscription (`/chat/subscribe`) never ends its body: every chunk on it is
//! one self-contained JSON event.

use super::noise::{self, CipherState, Handshake, KeyPair};
use super::proto::{self, AppRequest, FrameKind, Reassembler, ServiceFrame, TransportFrame};
use super::ws::{Message, Socket, WebSocket, WsError};
use crate::ProviderError;
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const LB_HOST: &str = "hatch.metaaivm.com";
pub const NOISE_PATH: &str = "/v1/noise";
pub const APP_ID: &str = "hatch-web";
/// Body bytes kept per stream while waiting for its end (history answers
/// are tens of KB).
const MAX_PENDING_BODY: usize = 8 << 20;

/// What one poll of the connection produced.
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    /// The first `response` frame of a stream that keeps going (subscribe).
    Responded {
        sid: i64,
        status: i32,
    },
    /// One JSON event on a subscription stream.
    Event {
        sid: i64,
        obj: Value,
    },
    /// A finished request: status and the parsed body (`{"_raw_text": ...}`
    /// when the body is not JSON).
    Complete {
        sid: i64,
        status: i32,
        body: Value,
    },
    Reset {
        sid: i64,
        code: u32,
        reason: String,
    },
}

#[derive(Default)]
struct Pending {
    status: i32,
    body: Vec<u8>,
}

pub struct HatchConn<S: Socket> {
    ws: WebSocket<S>,
    send: CipherState,
    recv: CipherState,
    reasm: Reassembler,
    pending: HashMap<i64, Pending>,
    next_stream: i64,
    next_chunk: i64,
}

fn transport(msg: impl std::fmt::Display) -> ProviderError {
    ProviderError::Transport(format!("muse: {msg}"))
}

pub(crate) fn ws_error(e: WsError) -> ProviderError {
    match e {
        // a refused upgrade is an HTTP answer: 401/403 means the session
        // tokens expired (or the fingerprint was refused), and the gateway
        // treats it like any other auth failure
        WsError::Handshake { status, body } => ProviderError::Http {
            status,
            body: super::redact(&body),
        },
        other => transport(super::redact(&other.to_string())),
    }
}

fn parse_body(raw: &[u8]) -> Value {
    if raw.is_empty() {
        return Value::Object(Default::default());
    }
    serde_json::from_slice(raw).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(raw);
        serde_json::json!({ "_raw_text": text.chars().take(4000).collect::<String>() })
    })
}

impl<S: Socket> HatchConn<S> {
    /// Runs the XX handshake as initiator on an open WebSocket: msg1 carries
    /// the 32-byte freshness nonce, msg3 is empty (standard VM), and an empty
    /// encrypted "kick" frame follows at once, or the server idle-closes
    /// within a second (muse-ai-api, memory/phase-2).
    pub fn handshake(mut ws: WebSocket<S>, timeout: Duration) -> crate::Result<Self> {
        let mut hs = Handshake::initiator(KeyPair::generate());
        let nonce = noise::random::<32>();
        let m1 = hs
            .write_msg1(&proto::msg1_payload(&nonce), None)
            .map_err(transport)?;
        ws.send_binary(&m1).map_err(ws_error)?;
        let deadline = Instant::now() + timeout;
        let m2 = loop {
            match ws.poll(Duration::from_millis(250)).map_err(ws_error)? {
                Some(Message::Binary(b)) => break b,
                Some(Message::Text(_)) => continue,
                None if Instant::now() > deadline => {
                    return Err(transport("o servidor não respondeu ao handshake Noise"))
                }
                None => continue,
            }
        };
        // msg2's payload is the attestation bundle; muse serves NON_TEE
        // evidence today, so there is nothing to verify yet
        hs.read_msg2(&m2).map_err(transport)?;
        let (m3, mut t) = hs.write_msg3(&[]).map_err(transport)?;
        ws.send_binary(&m3).map_err(ws_error)?;
        let kick = t.send.encrypt(&[], &[]).map_err(transport)?;
        ws.send_binary(&kick).map_err(ws_error)?;
        Ok(Self {
            ws,
            send: t.send,
            recv: t.recv,
            reasm: Reassembler::default(),
            pending: HashMap::new(),
            next_stream: 0,
            next_chunk: 0,
        })
    }

    /// Fires one request and returns its stream id. Bodies over 48 KB are
    /// split across transport frames under one chunk id.
    pub fn request(&mut self, verb: &str, path: &str, body: Option<&Value>) -> crate::Result<i64> {
        self.next_stream += 1;
        self.next_chunk += 1;
        let sid = self.next_stream;
        let body = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let mut headers = Vec::new();
        if !body.is_empty() {
            headers.push(("content-type".to_string(), "application/json".to_string()));
        }
        headers.push(("accept-language".to_string(), "en-US".to_string()));
        let frame = ServiceFrame {
            stream_id: sid,
            kind: FrameKind::Request(AppRequest {
                verb: verb.to_string(),
                path: path.to_string(),
                headers,
                body,
                end_body: true,
            }),
        }
        .encode();
        let sr = proto::service_request(proto::SERVICE_DAEMON, &frame);
        for f in proto::chunk(self.next_chunk, &sr) {
            let ct = self.send.encrypt(&[], &f.encode()).map_err(transport)?;
            self.ws.send_binary(&ct).map_err(ws_error)?;
        }
        Ok(sid)
    }

    /// The next thing the server said, or `None` after `timeout`. A frame
    /// that fails authentication is fatal: the receive nonce is out of step
    /// and every later frame would fail too.
    pub fn poll(&mut self, timeout: Duration) -> crate::Result<Option<Inbound>> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let ct = match self.ws.poll(left).map_err(ws_error)? {
                Some(Message::Binary(b)) => b,
                Some(Message::Text(_)) => continue,
                None => return Ok(None),
            };
            let pt = self
                .recv
                .decrypt(&[], &ct)
                .map_err(|_| transport("falha ao decifrar um quadro (nonce fora de passo)"))?;
            if pt.is_empty() {
                continue;
            }
            let Ok(tf) = TransportFrame::decode(&pt) else {
                continue;
            };
            let Some(full) = self.reasm.push(tf) else {
                continue;
            };
            let Ok(payload) = proto::service_response_payload(&full) else {
                continue;
            };
            let Ok(sf) = ServiceFrame::decode(&payload) else {
                continue;
            };
            if let Some(ev) = self.dispatch(sf) {
                return Ok(Some(ev));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }

    fn dispatch(&mut self, sf: ServiceFrame) -> Option<Inbound> {
        let sid = sf.stream_id;
        match sf.kind {
            FrameKind::Reset(r) => {
                self.pending.remove(&sid);
                Some(Inbound::Reset {
                    sid,
                    code: r.code,
                    reason: r.reason,
                })
            }
            FrameKind::Response(r) => {
                let p = self.pending.entry(sid).or_default();
                if r.status != 0 {
                    p.status = r.status;
                }
                p.body.extend_from_slice(&r.body);
                if r.end_body {
                    let p = self.pending.remove(&sid).unwrap_or_default();
                    Some(Inbound::Complete {
                        sid,
                        status: p.status,
                        body: parse_body(&p.body),
                    })
                } else {
                    Some(Inbound::Responded {
                        sid,
                        status: p.status,
                    })
                }
            }
            FrameKind::Body(c) => {
                if !c.data.is_empty() {
                    if let Ok(obj @ Value::Object(_)) = serde_json::from_slice::<Value>(&c.data) {
                        if obj.get("event").is_some() {
                            return Some(Inbound::Event { sid, obj });
                        }
                    }
                    let body = &mut self.pending.entry(sid).or_default().body;
                    // A subscription never ends, so what is not an event
                    // would pile up for the whole connection: past the cap,
                    // the oldest bytes go (no answer we read is that large).
                    if body.len() + c.data.len() > MAX_PENDING_BODY {
                        let keep = MAX_PENDING_BODY.saturating_sub(c.data.len());
                        let drop = body.len().saturating_sub(keep);
                        body.drain(..drop);
                    }
                    body.extend_from_slice(&c.data);
                }
                if c.end_body {
                    let p = self.pending.remove(&sid).unwrap_or_default();
                    return Some(Inbound::Complete {
                        sid,
                        status: p.status,
                        body: parse_body(&p.body),
                    });
                }
                None
            }
            FrameKind::Request(_) | FrameKind::Empty => None,
        }
    }

    pub fn close(&mut self) {
        self.ws.close();
    }
}

/// Builds the `wss://` path and query. Every value is percent-encoded: the
/// notary token carries dots and base64.
pub fn noise_path(vm_id: &str, auth_token: &str, notary_token: &str, request_id: &str) -> String {
    format!(
        "{NOISE_PATH}?vm_id={}&auth_token={}&notary_token={}&app_id={APP_ID}&request_id={}",
        enc(vm_id),
        enc(auth_token),
        enc(notary_token),
        enc(request_id)
    )
}

pub(crate) fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A fake Hatch VM for tests: WebSocket upgrade, Noise responder, and a
/// scripted router. The script sees every decoded request and answers with
/// service frames.
#[cfg(test)]
pub mod fake {
    use super::*;
    use crate::muse::proto::{AppResponse, BodyChunk};
    use crate::muse::ws::{accept_server, encode_frame, parse_frame};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    pub struct Server {
        s: TcpStream,
        buf: Vec<u8>,
        send: CipherState,
        recv: CipherState,
        reasm: Reassembler,
        pub head: String,
    }

    impl Server {
        fn read_ws(&mut self) -> Option<Vec<u8>> {
            loop {
                if let Some((_, op, p, used)) = parse_frame(&self.buf).unwrap() {
                    self.buf.drain(..used);
                    match op {
                        0x2 => return Some(p),
                        0x8 => return None,
                        _ => continue,
                    }
                }
                let mut b = [0u8; 65536];
                match self.s.read(&mut b) {
                    Ok(0) | Err(_) => return None,
                    Ok(n) => self.buf.extend_from_slice(&b[..n]),
                }
            }
        }

        fn write_ws(&mut self, data: &[u8]) {
            let _ = self.s.write_all(&encode_frame(0x2, data, None));
        }

        /// The next decoded request: `(stream_id, request)`.
        pub fn next_request(&mut self) -> Option<(i64, AppRequest)> {
            loop {
                let ct = self.read_ws()?;
                let pt = self.recv.decrypt(&[], &ct).expect("client frame decrypts");
                if pt.is_empty() {
                    continue; // the kick
                }
                let tf = TransportFrame::decode(&pt).unwrap();
                let Some(full) = self.reasm.push(tf) else {
                    continue;
                };
                // ServiceRequest: field 2 is the frame
                let mut payload = None;
                let mut i = 0;
                while i < full.len() {
                    let key = full[i];
                    i += 1;
                    if key == 0x08 {
                        i += 1;
                        continue;
                    }
                    let mut len = 0usize;
                    let mut shift = 0;
                    loop {
                        let b = full[i];
                        i += 1;
                        len |= ((b & 0x7f) as usize) << shift;
                        shift += 7;
                        if b < 0x80 {
                            break;
                        }
                    }
                    if key == 0x12 {
                        payload = Some(full[i..i + len].to_vec());
                    }
                    i += len;
                }
                let sf = ServiceFrame::decode(&payload.unwrap()).unwrap();
                if let FrameKind::Request(r) = sf.kind {
                    return Some((sf.stream_id, r));
                }
            }
        }

        pub fn send_frame(&mut self, sf: ServiceFrame) {
            let mut wrapped = Vec::new();
            let enc = sf.encode();
            wrapped.push(0x0a);
            let mut n = enc.len();
            while n >= 0x80 {
                wrapped.push((n as u8) | 0x80);
                n >>= 7;
            }
            wrapped.push(n as u8);
            wrapped.extend_from_slice(&enc);
            for f in proto::chunk(99, &wrapped) {
                let ct = self.send.encrypt(&[], &f.encode()).unwrap();
                self.write_ws(&ct);
            }
        }

        pub fn complete(&mut self, sid: i64, status: i32, body: &Value) {
            self.send_frame(ServiceFrame {
                stream_id: sid,
                kind: FrameKind::Response(AppResponse {
                    status,
                    headers: vec![],
                    body: body.to_string().into_bytes(),
                    end_body: true,
                }),
            });
        }

        pub fn open_stream(&mut self, sid: i64) {
            self.send_frame(ServiceFrame {
                stream_id: sid,
                kind: FrameKind::Response(AppResponse {
                    status: 200,
                    ..Default::default()
                }),
            });
        }

        pub fn event(&mut self, sid: i64, obj: &Value) {
            self.send_frame(ServiceFrame {
                stream_id: sid,
                kind: FrameKind::Body(BodyChunk {
                    data: obj.to_string().into_bytes(),
                    end_body: false,
                }),
            });
        }

        pub fn reset(&mut self, sid: i64, code: u32, reason: &str) {
            self.send_frame(ServiceFrame {
                stream_id: sid,
                kind: FrameKind::Reset(proto::Reset {
                    code,
                    reason: reason.into(),
                }),
            });
        }
    }

    /// Listens on loopback; `script` runs on the server thread after the
    /// handshake. Returns the port and the thread handle.
    pub fn spawn(
        script: impl FnOnce(&mut Server) + Send + 'static,
    ) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let head = accept_server(&mut s).unwrap();
            let mut srv = Server {
                s,
                buf: Vec::new(),
                send: placeholder(),
                recv: placeholder(),
                reasm: Reassembler::default(),
                head,
            };
            let mut hs = Handshake::responder(KeyPair::generate());
            let m1 = srv.read_ws().unwrap();
            let p1 = hs.read_msg1(&m1).unwrap();
            assert_eq!(&p1[..2], &[0x0a, 0x20], "msg1 carries the nonce");
            let m2 = hs.write_msg2(&[0x5a; 70], None).unwrap();
            srv.write_ws(&m2);
            let m3 = srv.read_ws().unwrap();
            let (_, t) = hs.read_msg3(&m3).unwrap();
            srv.send = t.send;
            srv.recv = t.recv;
            // the server's own greeting: a reset on stream 0, as Hatch does
            srv.reset(0, 3, "empty frame kind");
            script(&mut srv);
        });
        (port, h)
    }

    fn placeholder() -> CipherState {
        // replaced right after the handshake
        let mut a = Handshake::initiator(KeyPair::generate());
        let mut b = Handshake::responder(KeyPair::generate());
        b.read_msg1(&a.write_msg1(b"", None).unwrap()).unwrap();
        a.read_msg2(&b.write_msg2(b"", None).unwrap()).unwrap();
        a.write_msg3(b"").unwrap().1.send
    }

    pub fn connect(port: u16) -> HatchConn<TcpStream> {
        let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let ws = WebSocket::connect(
            tcp,
            "127.0.0.1",
            &noise_path("vm", "tok", "not", "req"),
            &[("Origin", "https://muse.ai".into())],
            Duration::from_secs(5),
        )
        .unwrap();
        HatchConn::handshake(ws, Duration::from_secs(5)).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn until<S: Socket>(c: &mut HatchConn<S>, pred: impl Fn(&Inbound) -> bool) -> Inbound {
        for _ in 0..200 {
            if let Some(ev) = c.poll(Duration::from_millis(50)).unwrap() {
                if pred(&ev) {
                    return ev;
                }
            }
        }
        panic!("nada chegou");
    }

    #[test]
    fn requests_and_answers_travel_through_noise_including_a_large_body() {
        let big = "x".repeat(120 * 1024);
        let big2 = big.clone();
        let (port, h) = fake::spawn(move |srv| {
            assert!(srv.head.contains("/v1/noise?vm_id=vm&auth_token=tok"));
            let (sid, req) = srv.next_request().unwrap();
            assert_eq!(
                (req.verb.as_str(), req.path.as_str()),
                ("POST", "/chat/stream")
            );
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            assert_eq!(body["message"].as_str().unwrap().len(), big2.len());
            assert!(req.end_body);
            assert!(req
                .headers
                .contains(&("content-type".into(), "application/json".into())));
            srv.complete(sid, 200, &json!({"message_id": "m-1"}));
            let (sid2, req2) = srv.next_request().unwrap();
            assert_eq!(req2.verb, "GET");
            assert!(req2.body.is_empty());
            srv.open_stream(sid2);
            srv.event(
                sid2,
                &json!({"event": "delta.text_append", "payload": {"text": "oi"}}),
            );
            srv.send_frame(ServiceFrame {
                stream_id: sid2,
                kind: FrameKind::Body(proto::BodyChunk {
                    data: b"not json".to_vec(),
                    end_body: true,
                }),
            });
            srv.reset(sid2 + 1, 6, "down");
        });
        let mut c = fake::connect(port);
        let sid = c
            .request("POST", "/chat/stream", Some(&json!({"message": big})))
            .unwrap();
        assert_eq!(sid, 1);
        let ack = until(&mut c, |e| matches!(e, Inbound::Complete { .. }));
        assert_eq!(
            ack,
            Inbound::Complete {
                sid: 1,
                status: 200,
                body: json!({"message_id": "m-1"})
            }
        );
        let s2 = c.request("GET", "/chat/history", None).unwrap();
        assert_eq!(
            until(&mut c, |_| true),
            Inbound::Responded {
                sid: s2,
                status: 200
            }
        );
        match until(&mut c, |_| true) {
            Inbound::Event { sid, obj } => {
                assert_eq!(sid, s2);
                assert_eq!(obj["payload"]["text"], "oi");
            }
            other => panic!("{other:?}"),
        }
        match until(&mut c, |_| true) {
            Inbound::Complete { body, status, .. } => {
                assert_eq!(status, 200);
                assert_eq!(body["_raw_text"], "not json");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            until(
                &mut c,
                |e| matches!(e, Inbound::Reset { sid, .. } if *sid != 0)
            ),
            Inbound::Reset {
                sid: s2 + 1,
                code: 6,
                reason: "down".into()
            }
        );
        h.join().unwrap();
    }

    #[test]
    fn the_noise_url_percent_encodes_every_token() {
        let p = noise_path("v-1", "a.b+c/d=", "endorsement.v1.x==", "r");
        assert_eq!(
            p,
            "/v1/noise?vm_id=v-1&auth_token=a.b%2Bc%2Fd%3D&notary_token=endorsement.v1.x%3D%3D&app_id=hatch-web&request_id=r"
        );
    }
}
