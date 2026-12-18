//! Fake gateway for the connector integration tests: a tiny HTTP server that
//! speaks the `/agent/*` + `/v1/pairing-codes` side of docs/mobile-protocol.md
//! and drives a scripted command sequence against the real local API.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Value};
use zerith_mobile::http::{self, Request};

use super::cmd;

#[derive(Debug, Clone, PartialEq)]
pub struct FakeEvent {
    pub turn_id: String,
    pub kind: String,
    pub data: Value,
    pub seq: u64,
    pub auth: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FakeResponse {
    pub status: u16,
    pub headers: Value,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct FakeAttempt {
    pub turn_id: String,
    pub kind: String,
    pub accepted: bool,
}

#[derive(Debug)]
pub struct FakeState {
    pub token: String,
    pub workspace: String,
    pub polls: usize,
    pub polls_ok: usize,
    pub fail_first_polls: usize,
    pub fail_after_connect: usize,
    pub poll_auths: Vec<Option<String>>,
    pub respond_auths: Vec<Option<String>>,
    pub event_auths: Vec<Option<String>>,
    pub pairing_auths: Vec<Option<String>>,
    pub auth_failures: usize,
    pub issued: HashSet<String>,
    pub responds: HashMap<String, FakeResponse>,
    pub events: Vec<FakeEvent>,
    pub event_attempts: Vec<FakeAttempt>,
    pub terminals: HashMap<String, String>,
    pub event_seq: HashMap<String, u64>,
    pub created_session_id: Option<String>,
    pub started_turn_id: Option<String>,
    pub fail_event_attempts: usize,
    pub conflict_on_done: bool,
    pub pairing_fail: bool,
    pub pairing_code: Value,
    pub pairing_requests: Vec<Value>,
    pub pairing_request_auths: Vec<Option<String>>,
}

impl FakeState {
    fn authorized(&self, auth: &Option<String>) -> bool {
        auth.as_deref() == Some(format!("Bearer {}", self.token).as_str())
    }
}

pub struct FakeGateway {
    pub url: String,
    addr: SocketAddr,
    pub state: Arc<Mutex<FakeState>>,
    stop: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl FakeGateway {
    /// Starts the fake gateway. It expects `Bearer <token>` on every agent
    /// route and drives one scripted session: health -> create session ->
    /// start turn -> (after the turn's terminal event) get turn + get session
    /// + list + late steer -> patch title -> delete session.
    pub fn start(token: &str, workspace: &str) -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").expect("fake gateway bind");
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let state = Arc::new(Mutex::new(FakeState {
            token: token.to_string(),
            workspace: workspace.to_string(),
            polls: 0,
            polls_ok: 0,
            fail_first_polls: 0,
            fail_after_connect: 0,
            poll_auths: Vec::new(),
            respond_auths: Vec::new(),
            event_auths: Vec::new(),
            pairing_auths: Vec::new(),
            auth_failures: 0,
            issued: HashSet::new(),
            responds: HashMap::new(),
            events: Vec::new(),
            event_attempts: Vec::new(),
            terminals: HashMap::new(),
            event_seq: HashMap::new(),
            created_session_id: None,
            started_turn_id: None,
            fail_event_attempts: 0,
            conflict_on_done: false,
            pairing_fail: false,
            pairing_code: json!({
                "code": "WXYZ-2345",
                "expiresAt": zerith_mobile::util::now_ms() + 300_000,
                "expiresIn": 300,
                "gatewayUrl": url,
            }),
            pairing_requests: Vec::new(),
            pairing_request_auths: Vec::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let state_thread = state.clone();
        let stop_thread = stop.clone();
        let join = std::thread::Builder::new()
            .name("fake-gateway".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stop_thread.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let _ = stream.set_nodelay(true);
                    let st = state_thread.clone();
                    std::thread::spawn(move || handle_conn(&st, stream));
                }
            })
            .expect("spawn fake gateway");
        Arc::new(Self {
            url,
            addr,
            state,
            stop,
            join: Mutex::new(Some(join)),
        })
    }

    pub fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for FakeGateway {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(j) = self.join.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = j.join();
        }
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &Value) {
    let reason = http::reason(status);
    if status == 204 {
        let _ = write!(
            stream,
            "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    } else {
        let text = body.to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len()
        );
    }
    let _ = stream.flush();
}

fn handle_conn(state: &Arc<Mutex<FakeState>>, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let req = match http::read_request(&mut stream) {
        Ok(r) => r,
        Err(Some(e)) => {
            write_response(
                &mut stream,
                e.status,
                &json!({"error": e.msg, "code": "bad_request"}),
            );
            return;
        }
        Err(None) => return,
    };
    let (status, body) = route(state, &req);
    write_response(&mut stream, status, &body);
}

fn issue(
    state: &mut FakeState,
    out: &mut Vec<Value>,
    id: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) {
    if state.issued.insert(id.to_string()) {
        out.push(cmd(id, method, path, body));
    }
}

/// Scripted commands: each poll returns whatever phase is ready and not yet
/// issued.
fn next_commands(state: &mut FakeState) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let created = state.created_session_id.clone();
    let started = state.started_turn_id.clone();
    match (created, started) {
        (None, _) => {
            issue(state, &mut out, "c-health", "GET", "/v1/health", None);
            let ws = state.workspace.clone();
            let create_body = json!({"title": "Sessão via gateway", "workspace": ws});
            issue(
                state,
                &mut out,
                "c-create",
                "POST",
                "/v1/sessions",
                Some(&create_body),
            );
        }
        (Some(sid), None) => {
            let path = format!("/v1/sessions/{sid}/turns");
            let start_body = json!({"text": "olá pelo gateway", "reasoningEffort": "low"});
            issue(state, &mut out, "c-start", "POST", &path, Some(&start_body));
        }
        (Some(sid), Some(tid)) => {
            if !state.issued.contains("c-get-turn") {
                if state.terminals.contains_key(&tid) {
                    issue(
                        state,
                        &mut out,
                        "c-get-turn",
                        "GET",
                        &format!("/v1/turns/{tid}"),
                        None,
                    );
                    issue(
                        state,
                        &mut out,
                        "c-get-session",
                        "GET",
                        &format!("/v1/sessions/{sid}?limit=10"),
                        None,
                    );
                    issue(
                        state,
                        &mut out,
                        "c-list",
                        "GET",
                        "/v1/sessions?limit=50",
                        None,
                    );
                    let steer_body = json!({"text": "tarde demais"});
                    issue(
                        state,
                        &mut out,
                        "c-steer-late",
                        "POST",
                        &format!("/v1/turns/{tid}/steer"),
                        Some(&steer_body),
                    );
                }
            } else if !state.issued.contains("c-patch") {
                let all_done = ["c-get-turn", "c-get-session", "c-list", "c-steer-late"]
                    .iter()
                    .all(|id| state.responds.contains_key(*id));
                if all_done {
                    let patch_body = json!({"title": "Renomeada pelo gateway"});
                    issue(
                        state,
                        &mut out,
                        "c-patch",
                        "PATCH",
                        &format!("/v1/sessions/{sid}"),
                        Some(&patch_body),
                    );
                }
            } else if state.responds.contains_key("c-patch") && !state.issued.contains("c-delete") {
                issue(
                    state,
                    &mut out,
                    "c-delete",
                    "DELETE",
                    &format!("/v1/sessions/{sid}"),
                    None,
                );
            }
        }
    }
    out
}

fn route(state: &Arc<Mutex<FakeState>>, req: &Request) -> (u16, Value) {
    let Some(path) = Some(req.path.as_str()) else {
        return (
            404,
            json!({"error": "rota desconhecida", "code": "not_found"}),
        );
    };
    let auth = req.header("authorization").map(str::to_string);
    match (req.method.as_str(), path) {
        ("POST", "/agent/poll") => {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.polls += 1;
            st.poll_auths.push(auth.clone());
            if !st.authorized(&auth) {
                st.auth_failures += 1;
                return (
                    401,
                    json!({"error": "não autorizado", "code": "unauthorized"}),
                );
            }
            if st.fail_first_polls > 0 {
                st.fail_first_polls -= 1;
                return (
                    503,
                    json!({"error": "gateway ocupado", "code": "gateway_unavailable"}),
                );
            }
            if st.polls_ok >= 1 && st.fail_after_connect > 0 {
                st.fail_after_connect -= 1;
                return (
                    503,
                    json!({"error": "gateway reiniciando", "code": "gateway_unavailable"}),
                );
            }
            st.polls_ok += 1;
            let commands = next_commands(&mut st);
            (
                200,
                json!({"commands": commands, "serverTime": zerith_mobile::util::now_ms()}),
            )
        }
        ("POST", "/agent/respond") => {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.respond_auths.push(auth.clone());
            if !st.authorized(&auth) {
                st.auth_failures += 1;
                return (
                    401,
                    json!({"error": "não autorizado", "code": "unauthorized"}),
                );
            }
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let id = body["id"].as_str().unwrap_or("").to_string();
            let status = body["status"].as_u64().unwrap_or(0) as u16;
            let body_text = body["body"].as_str().unwrap_or("").to_string();
            if id == "c-create" {
                if let Ok(v) = serde_json::from_str::<Value>(&body_text) {
                    st.created_session_id = v["session"]["id"].as_str().map(str::to_string);
                }
            }
            if id == "c-start" {
                if let Ok(v) = serde_json::from_str::<Value>(&body_text) {
                    st.started_turn_id = v["turnId"].as_str().map(str::to_string);
                }
            }
            st.responds.insert(
                id,
                FakeResponse {
                    status,
                    headers: body["headers"].clone(),
                    body: body_text,
                },
            );
            (204, Value::Null)
        }
        ("POST", "/agent/events") => {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.event_auths.push(auth.clone());
            if !st.authorized(&auth) {
                st.auth_failures += 1;
                return (
                    401,
                    json!({"error": "não autorizado", "code": "unauthorized"}),
                );
            }
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let turn_id = body["turnId"].as_str().unwrap_or("").to_string();
            let kind = body["type"].as_str().unwrap_or("").to_string();
            let data = body["data"].clone();
            let terminal = matches!(kind.as_str(), "done" | "failed" | "cancelled");
            if st.fail_event_attempts > 0 {
                st.fail_event_attempts -= 1;
                st.event_attempts.push(FakeAttempt {
                    turn_id,
                    kind,
                    accepted: false,
                });
                return (
                    503,
                    json!({"error": "temporariamente indisponível", "code": "gateway_unavailable"}),
                );
            }
            if st.terminals.contains_key(&turn_id) {
                st.event_attempts.push(FakeAttempt {
                    turn_id,
                    kind,
                    accepted: false,
                });
                return (
                    409,
                    json!({"error": "turno já finalizado", "code": "turn_already_terminal"}),
                );
            }
            if terminal && st.conflict_on_done {
                // Simulates a terminal the gateway had already recorded: it
                // answers 409 and the PC must not retry it.
                st.event_attempts.push(FakeAttempt {
                    turn_id: turn_id.clone(),
                    kind: kind.clone(),
                    accepted: false,
                });
                st.terminals.insert(turn_id, kind);
                return (
                    409,
                    json!({"error": "turno já finalizado", "code": "turn_already_terminal"}),
                );
            }
            let seq = st.event_seq.entry(turn_id.clone()).or_insert(0);
            *seq += 1;
            let seq = *seq;
            st.event_attempts.push(FakeAttempt {
                turn_id: turn_id.clone(),
                kind: kind.clone(),
                accepted: true,
            });
            st.events.push(FakeEvent {
                turn_id: turn_id.clone(),
                kind: kind.clone(),
                data,
                seq,
                auth,
            });
            if terminal {
                st.terminals.insert(turn_id, kind);
            }
            (202, json!({"ok": true, "seq": seq}))
        }
        ("POST", "/v1/pairing-codes") => {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.pairing_auths.push(auth.clone());
            st.pairing_request_auths.push(auth.clone());
            if !st.authorized(&auth) {
                st.auth_failures += 1;
                return (
                    401,
                    json!({"error": "não autorizado", "code": "unauthorized"}),
                );
            }
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            st.pairing_requests.push(body);
            if st.pairing_fail {
                return (
                    503,
                    json!({"error": "gateway indisponível para pareamento", "code": "gateway_unavailable"}),
                );
            }
            (200, st.pairing_code.clone())
        }
        _ => (
            404,
            json!({"error": "rota desconhecida", "code": "not_found"}),
        ),
    }
}
