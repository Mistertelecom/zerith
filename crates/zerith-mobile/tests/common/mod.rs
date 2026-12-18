//! Shared harness of the integration tests: a real `MobileHub` + real local
//! HTTP server on an ephemeral loopback port, a scripted executor (no model is
//! ever called), an observer that records what the handlers delivered to the
//! turn, a tiny HTTP client and a fake gateway for the connector tests.

#![allow(dead_code)]

pub mod fake_gateway;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zerith_core::Paths;
use zerith_mobile::config::MobileConfig;
use zerith_mobile::engine::{ExecOutcome, TurnExecutor, TurnIo, TurnJob};
use zerith_mobile::hub::{MobileHub, TurnObserver};
use zerith_mobile::server::MobileServer;
use zerith_mobile::types::DoneReport;

/// A scripted turn: receives the job, the turn channels and the emit callback.
pub type Script =
    dyn Fn(&TurnJob, &TurnIo, &mut dyn FnMut(&str, Value)) -> ExecOutcome + Send + Sync;

pub struct MockExecutor {
    pub script: Arc<Script>,
}

impl TurnExecutor for MockExecutor {
    fn execute(
        &self,
        job: &TurnJob,
        io: &TurnIo,
        emit: &mut dyn FnMut(&str, Value),
    ) -> ExecOutcome {
        (self.script)(job, io, emit)
    }
}

/// Builds a scripted executor.
pub fn mock<F>(f: F) -> Arc<dyn TurnExecutor>
where
    F: Fn(&TurnJob, &TurnIo, &mut dyn FnMut(&str, Value)) -> ExecOutcome + Send + Sync + 'static,
{
    Arc::new(MockExecutor {
        script: Arc::new(f),
    })
}

/// A `done` report shaped like the real engine's, with deterministic numbers.
pub fn report(
    job: &TurnJob,
    text: &str,
    message_id: i64,
    user_message_id: Option<i64>,
) -> DoneReport {
    DoneReport {
        turn_id: job.turn_id.clone(),
        session_id: job.session_id.clone(),
        message_id: Some(message_id),
        user_message_id,
        text: text.to_string(),
        prompt_tokens: 120,
        completion_tokens: 30,
        cache_read_tokens: 5,
        cache_write_tokens: 2,
        saved_tokens: 7,
        model_used: Some("mock-model".into()),
        account_id: Some("mock".into()),
        stop_reason: "done".into(),
    }
}

/// What the handlers delivered to a turn, as observed by the test observer.
#[derive(Debug, Clone, PartialEq)]
pub enum Observed {
    Approval { id: u64, decision: String },
    Question { id: u64, answers: Vec<String> },
    Steer { text: String },
    Cancel,
}

/// Test observer: forwards every delivery to a channel the scripted turn reads.
pub struct RecordingObserver {
    pub tx: mpsc::Sender<Observed>,
}

impl RecordingObserver {
    pub fn new() -> (Arc<Self>, mpsc::Receiver<Observed>) {
        let (tx, rx) = mpsc::channel();
        (Arc::new(Self { tx }), rx)
    }
}

impl TurnObserver for RecordingObserver {
    fn approval(&self, _turn_id: &str, approval_id: u64, decision: &str) {
        let _ = self.tx.send(Observed::Approval {
            id: approval_id,
            decision: decision.to_string(),
        });
    }
    fn question(&self, _turn_id: &str, question_id: u64, answers: &[String]) {
        let _ = self.tx.send(Observed::Question {
            id: question_id,
            answers: answers.to_vec(),
        });
    }
    fn steer(&self, _turn_id: &str, text: &str) {
        let _ = self.tx.send(Observed::Steer {
            text: text.to_string(),
        });
    }
    fn cancel(&self, _turn_id: &str) {
        let _ = self.tx.send(Observed::Cancel);
    }
}

/// One live test environment: temp data root + workspace, hub, HTTP server.
pub struct TestEnv {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub workspace: PathBuf,
    pub hub: MobileHub,
    pub server: MobileServer,
    pub base: String,
    pub agent: ureq::Agent,
    pub sse_agent: ureq::Agent,
    pub raw_addr: std::net::SocketAddr,
}

impl TestEnv {
    pub fn start(executor: Arc<dyn TurnExecutor>) -> Self {
        Self::with(executor, None, |_| {})
    }

    pub fn with_observer(executor: Arc<dyn TurnExecutor>, observer: Arc<dyn TurnObserver>) -> Self {
        Self::with(executor, Some(observer), |_| {})
    }

    pub fn with(
        executor: Arc<dyn TurnExecutor>,
        observer: Option<Arc<dyn TurnObserver>>,
        configure: impl FnOnce(&mut MobileConfig),
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("root");
        let workspace = dir.path().join("projeto");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let paths = Paths::with_root(&root);
        let mut config = MobileConfig {
            workspace: Some(workspace.clone()),
            bind: Some("127.0.0.1:0".into()),
            name: Some("PC-Testes".into()),
            ..Default::default()
        };
        configure(&mut config);
        let mut hub = MobileHub::new(paths, config, executor);
        if let Some(obs) = observer {
            hub = hub.with_observer(obs);
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let server = MobileServer::start_on(listener, hub.clone()).expect("start server");
        let base = server.url();
        let raw_addr = server.local_addr();
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(20))
            .timeout_write(Duration::from_secs(10))
            .redirects(0)
            .build();
        let sse_agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(20))
            .timeout_write(Duration::from_secs(10))
            .redirects(0)
            .build();
        Self {
            dir,
            root,
            workspace,
            hub,
            server,
            base,
            agent,
            sse_agent,
            raw_addr,
        }
    }

    /// Sends one JSON request and returns `(status, parsed JSON or Null)`.
    pub fn request(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
        let url = format!("{}{}", self.base, path);
        let req = self
            .agent
            .request(method, &url)
            .set("Accept", "application/json");
        let response = match body {
            Some(b) => req
                .set("Content-Type", "application/json")
                .send_string(&b.to_string()),
            None if method == "GET" => req.call(),
            None => req.send_string(""),
        };
        let (status, text) = match response {
            Ok(resp) => (resp.status(), resp.into_string().unwrap_or_default()),
            Err(ureq::Error::Status(code, resp)) => (code, resp.into_string().unwrap_or_default()),
            Err(e) => panic!("falha de transporte em {method} {path}: {e}"),
        };
        let parsed = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or_else(|e| {
                panic!("resposta não-JSON em {method} {path} ({status}): {e}: {text}")
            })
        };
        (status, parsed)
    }

    /// POST with a raw (possibly malformed) body string.
    pub fn post_text(&self, path: &str, body: &str) -> (u16, Value) {
        let url = format!("{}{}", self.base, path);
        let response = self
            .agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json")
            .send_string(body);
        let (status, text) = match response {
            Ok(resp) => (resp.status(), resp.into_string().unwrap_or_default()),
            Err(ureq::Error::Status(code, resp)) => (code, resp.into_string().unwrap_or_default()),
            Err(e) => panic!("falha de transporte em POST {path}: {e}"),
        };
        let parsed = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("resposta não-JSON ({status}): {e}: {text}"))
        };
        (status, parsed)
    }

    pub fn get(&self, path: &str) -> (u16, Value) {
        self.request("GET", path, None)
    }
    pub fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.request("POST", path, Some(&body))
    }
    pub fn patch(&self, path: &str, body: Value) -> (u16, Value) {
        self.request("PATCH", path, Some(&body))
    }
    pub fn delete(&self, path: &str) -> (u16, Value) {
        self.request("DELETE", path, None)
    }

    /// Creates a session through the API and returns its summary.
    pub fn create_session(&self, body: Value) -> Value {
        let (status, resp) = self.post("/v1/sessions", body);
        assert_eq!(status, 201, "POST /v1/sessions falhou: {resp}");
        resp["session"].clone()
    }

    /// Starts a turn through the API and returns `(turnId, response body)`.
    pub fn start_turn(&self, session_id: &str, body: Value) -> (String, Value) {
        let (status, resp) = self.post(&format!("/v1/sessions/{session_id}/turns"), body);
        assert_eq!(status, 202, "POST turns falhou: {resp}");
        let turn_id = resp["turnId"].as_str().expect("turnId string").to_string();
        (turn_id, resp)
    }

    /// Polls `GET /v1/turns/:id` until `pred` holds (max 10 s).
    pub fn wait_turn(&self, turn_id: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (status, v) = self.get(&format!("/v1/turns/{turn_id}"));
            assert_eq!(status, 200, "GET turn: {v}");
            if pred(&v) {
                return v;
            }
            if Instant::now() > deadline {
                panic!("timeout esperando turno {turn_id}: último estado {v}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn wait_done(&self, turn_id: &str) -> Value {
        self.wait_turn(turn_id, |v| v["state"] != "running")
    }

    /// Opens an SSE stream. Panics with the JSON error body on a non-200.
    pub fn open_sse(&self, path: &str, last_event_id: Option<&str>) -> SseStream {
        let url = format!("{}{}", self.base, path);
        let mut req = self.sse_agent.get(&url).set("Accept", "text/event-stream");
        if let Some(id) = last_event_id {
            req = req.set("Last-Event-ID", id);
        }
        match req.call() {
            Ok(resp) => {
                assert_eq!(resp.status(), 200);
                assert_eq!(
                    resp.header("content-type"),
                    Some("text/event-stream; charset=utf-8")
                );
                assert_eq!(resp.header("cache-control"), Some("no-cache"));
                assert_eq!(resp.header("x-accel-buffering"), Some("no"));
                // A API local não é CORS: nenhum cabeçalho Access-Control-*.
                assert_eq!(resp.header("access-control-allow-origin"), None);
                SseStream {
                    reader: BufReader::new(resp.into_reader()),
                }
            }
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                panic!("SSE {path} respondeu {code}: {body}");
            }
            Err(e) => panic!("falha de transporte no SSE {path}: {e}"),
        }
    }

    /// Raw exchange over a plain TCP socket: writes `raw` and returns the whole
    /// response as text (used for parser limits and `OPTIONS *`).
    pub fn raw(&self, raw: &str) -> String {
        let mut stream = TcpStream::connect(self.raw_addr).expect("connect raw");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut out = String::new();
        let _ = stream.read_to_string(&mut out);
        out
    }
}

/// One parsed SSE frame.
#[derive(Debug, Clone, PartialEq)]
pub struct SseFrame {
    pub id: u64,
    pub event: String,
    pub data: Value,
}

impl SseFrame {
    pub fn is_terminal(&self) -> bool {
        matches!(self.event.as_str(), "done" | "failed" | "cancelled")
    }
}

/// SSE reader over the live HTTP stream.
pub struct SseStream {
    reader: BufReader<Box<dyn Read + Send + Sync>>,
}

impl SseStream {
    /// Reads the next complete event frame; `None` at EOF. Heartbeat comment
    /// lines (`: ping`) are skipped.
    pub fn next_frame(&mut self) -> Option<SseFrame> {
        loop {
            let mut id: Option<u64> = None;
            let mut event: Option<String> = None;
            let mut data = String::new();
            let mut any_field = false;
            let mut eof = false;
            loop {
                let mut line = String::new();
                let n = self.reader.read_line(&mut line).unwrap_or(0);
                if n == 0 {
                    eof = true;
                    break;
                }
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    if any_field {
                        break;
                    }
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(v) = line.strip_prefix("id: ") {
                    id = Some(v.trim().parse::<u64>().expect("id numérico"));
                    any_field = true;
                } else if let Some(v) = line.strip_prefix("event: ") {
                    event = Some(v.to_string());
                    any_field = true;
                } else if let Some(v) = line.strip_prefix("data: ") {
                    data.push_str(v);
                    any_field = true;
                } else {
                    panic!("linha SSE inesperada: {line:?}");
                }
            }
            if any_field {
                let event = event.expect("event: em todo frame");
                let parsed: Value = serde_json::from_str(&data)
                    .unwrap_or_else(|e| panic!("data SSE não é JSON ({e}): {data}"));
                return Some(SseFrame {
                    id: id.expect("id: em todo frame"),
                    event,
                    data: parsed,
                });
            }
            if eof {
                return None;
            }
        }
    }

    /// Reads frames until (and including) the first terminal event.
    pub fn collect_until_terminal(&mut self) -> Vec<SseFrame> {
        let mut out = Vec::new();
        while let Some(f) = self.next_frame() {
            let terminal = f.is_terminal();
            out.push(f);
            if terminal {
                break;
            }
        }
        out
    }

    /// Reads frames until EOF.
    pub fn collect_to_eof(&mut self) -> Vec<SseFrame> {
        let mut out = Vec::new();
        while let Some(f) = self.next_frame() {
            out.push(f);
        }
        out
    }
}

/// Asserts that `frames` have contiguous ids `1..=n` and exactly one terminal
/// event, which is the last frame.
pub fn assert_stream_shape(frames: &[SseFrame], expected_events: &[&str]) {
    let ids: Vec<u64> = frames.iter().map(|f| f.id).collect();
    let expected_ids: Vec<u64> = (1..=frames.len() as u64).collect();
    assert_eq!(
        ids,
        expected_ids,
        "ids devem ser 1..=n: {:?}",
        frames.iter().map(|f| (&f.event, f.id)).collect::<Vec<_>>()
    );
    let kinds: Vec<&str> = frames.iter().map(|f| f.event.as_str()).collect();
    assert_eq!(kinds, expected_events);
    let terminals = frames.iter().filter(|f| f.is_terminal()).count();
    assert_eq!(terminals, 1, "exatamente um evento terminal: {kinds:?}");
    assert!(
        frames.last().is_some_and(|f| f.is_terminal()),
        "o terminal é o último"
    );
}

/// JSON assertion helper: body is the contract error envelope.
pub fn assert_error(status: u16, body: &Value, expected_status: u16, expected_code: &str) {
    assert_eq!(status, expected_status, "status inesperado: {body}");
    assert_eq!(body["code"], expected_code, "code inesperado: {body}");
    assert!(
        body["error"].as_str().is_some_and(|e| !e.is_empty()),
        "error legível ausente: {body}"
    );
}

/// One simple command batch for the fake gateway.
pub fn cmd(id: &str, method: &str, path: &str, body: Option<&Value>) -> Value {
    json!({
        "id": id,
        "method": method,
        "path": path,
        "headers": {"content-type": "application/json", "accept": "application/json"},
        "body": body.map(|b| b.to_string()).unwrap_or_default(),
    })
}
