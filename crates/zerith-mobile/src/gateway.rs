//! Gateway connector: the PC only makes outbound HTTPS requests to the
//! gateway.
//!
//! - `POST /agent/poll` long-polls (up to `waitMs`) for forwarded `/v1/*`
//!   commands, runs each one concurrently against the local API and answers
//!   through `POST /agent/respond`.
//! - A publisher thread drains the hub's [`crate::hub::EventOutbox`] and posts
//!   every turn event, in order, to `POST /agent/events` (one terminal per turn
//!   is guaranteed by the hub). Terminal and interactive events are retried
//!   with backoff until delivered (or until the 409 "already terminal" answer).
//! - `POST /v1/pairing` asks `POST /v1/pairing-codes` for a pairing code.
//!
//! The agent token is only ever written into the `Authorization` header. It is
//! never logged, never put in an error message, and redirects are disabled so
//! it cannot be forwarded to another host.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::config::MobileConfig;
use crate::hub::{EventOutbox, MobileHub, PublishedEvent};
use crate::types::{Event, PROTOCOL_VERSION};
use crate::util::{ellipsize, now_ms};

// ---------------------------------------------------------------------------
// Connector status (local diagnostics, never carries the token)
// ---------------------------------------------------------------------------

/// Snapshot of the connector for `GET /v1/connector` / `zerith mobile status`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConnectorInfo {
    pub configured: bool,
    pub online: bool,
    pub gateway: Option<String>,
    pub agent_name: String,
    pub last_ok_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_event_at: Option<i64>,
    pub events_sent: u64,
    pub reconnects: u64,
    pub connected_since: Option<i64>,
    had_contact: bool,
}

/// Shared connector state updated by the poll and event threads.
#[derive(Debug, Default)]
pub struct ConnectorStatus {
    inner: Mutex<ConnectorInfo>,
}

impl ConnectorStatus {
    pub fn new(config: &MobileConfig) -> Self {
        Self {
            inner: Mutex::new(ConnectorInfo {
                configured: config.connector_configured(),
                online: false,
                gateway: config.gateway_url(),
                agent_name: config.agent_name(),
                ..ConnectorInfo::default()
            }),
        }
    }

    pub fn snapshot(&self) -> ConnectorInfo {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_online(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).online
    }

    /// A successful poll: marks the agent online, clears the last error and
    /// updates `lastOkAt`. Returns whether this was a (re)connection.
    pub fn mark_online(&self) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let was_online = g.online;
        let now = now_ms();
        if !was_online {
            g.connected_since = Some(now);
            if g.had_contact {
                g.reconnects = g.reconnects.saturating_add(1);
            }
            g.had_contact = true;
        }
        g.online = true;
        g.last_ok_at = Some(now);
        g.last_error = None;
        !was_online
    }

    /// The poll failed: marks the agent offline and records a sanitized reason.
    pub fn mark_offline(&self, error: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.online = false;
        g.connected_since = None;
        g.last_error = Some(error.to_string());
    }

    /// Records a non-fatal error (e.g. one event rejected) without touching
    /// the online flag owned by the poll loop.
    pub fn note_error(&self, error: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.last_error = Some(error.to_string());
    }

    pub fn note_event_delivered(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.events_sent = g.events_sent.saturating_add(1);
        g.last_event_at = Some(now_ms());
    }
}

// ---------------------------------------------------------------------------
// Small HTTP client over ureq (already in the workspace)
// ---------------------------------------------------------------------------

enum HttpResult {
    Ok { status: u16, body: String },
    Status { status: u16, body: String },
    Transport(String),
}

/// Removes any accidental occurrence of the token, applies the shared secret
/// redactor and caps the length. Every error string that can reach a log or a
/// response goes through this.
fn safe_message(msg: &str, token: &str) -> String {
    let mut s = msg.replace(token, "***");
    s = zerith_security::redact(&s);
    ellipsize(&s, 300)
}

/// Readable message from a gateway error response: prefers the contract's
/// `{error, code}` body, never echoes huge bodies.
fn gateway_error_text(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body).ok().and_then(|v| {
        let error = v.get("error").and_then(Value::as_str).map(str::to_string);
        let code = v.get("code").and_then(Value::as_str).map(str::to_string);
        match (error, code) {
            (Some(e), Some(c)) => Some(format!("{e} ({c})")),
            (Some(e), None) => Some(e),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        }
    });
    match detail {
        Some(d) => format!("HTTP {status}: {}", ellipsize(&d, 180)),
        None => format!("HTTP {status}"),
    }
}

/// Extracts an embedded IPv4 address from wildcard DNS domains such as
/// `zerith.179.108.156.6.sslip.io`, `zerith-179-108-156-6.sslip.io`, or `*.nip.io`.
fn parse_embedded_ip_host(host: &str) -> Option<Ipv4Addr> {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let prefix = lower
        .strip_suffix(".sslip.io")
        .or_else(|| lower.strip_suffix(".nip.io"))?;
    let parts: Vec<&str> = prefix.split('.').collect();
    // Dotted form: `<sub...>.A.B.C.D.sslip.io`
    if parts.len() >= 4 {
        let tail = &parts[parts.len() - 4..];
        if let (Ok(a), Ok(b), Ok(c), Ok(d)) = (
            tail[0].parse::<u8>(),
            tail[1].parse::<u8>(),
            tail[2].parse::<u8>(),
            tail[3].parse::<u8>(),
        ) {
            return Some(Ipv4Addr::new(a, b, c, d));
        }
    }
    // Dashed form: `zerith-A-B-C-D.sslip.io` or `A-B-C-D.sslip.io`
    let last_label = parts.last()?;
    let dash_parts: Vec<&str> = last_label.split('-').collect();
    if dash_parts.len() >= 4 {
        let tail = &dash_parts[dash_parts.len() - 4..];
        if let (Ok(a), Ok(b), Ok(c), Ok(d)) = (
            tail[0].parse::<u8>(),
            tail[1].parse::<u8>(),
            tail[2].parse::<u8>(),
            tail[3].parse::<u8>(),
        ) {
            return Some(Ipv4Addr::new(a, b, c, d));
        }
    }
    None
}

/// DNS resolver with last-known-good IP caching and `*.sslip.io` / `*.nip.io`
/// fallback so transient Windows DNS hiccups (`os error 11001`) do not drop the
/// mobile connector while TLS SNI and the `Host` header remain untouched.
#[derive(Default)]
struct ResilientResolver {
    cache: Mutex<HashMap<String, Vec<SocketAddr>>>,
}

impl ResilientResolver {
    fn fallback(&self, netloc: &str) -> Option<Vec<SocketAddr>> {
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(netloc)
            .cloned()
        {
            if !cached.is_empty() {
                return Some(cached);
            }
        }
        let (host, port_str) = netloc.rsplit_once(':')?;
        let port = port_str.parse::<u16>().ok()?;
        let ip = parse_embedded_ip_host(host)?;
        Some(vec![SocketAddr::new(IpAddr::V4(ip), port)])
    }
}

struct SharedResolver(Arc<ResilientResolver>);

impl ureq::Resolver for SharedResolver {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        match netloc.to_socket_addrs() {
            Ok(iter) => {
                let addrs: Vec<SocketAddr> = iter.collect();
                if !addrs.is_empty() {
                    self.0
                        .cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(netloc.to_string(), addrs.clone());
                    return Ok(addrs);
                }
                if let Some(fb) = self.0.fallback(netloc) {
                    return Ok(fb);
                }
                Ok(addrs)
            }
            Err(err) => {
                if let Some(fb) = self.0.fallback(netloc) {
                    Ok(fb)
                } else {
                    Err(err)
                }
            }
        }
    }
}

/// The gateway base URL and the agent token. `Debug` never prints the token.
#[derive(Clone)]
pub struct GatewayClient {
    base: String,
    token: String,
    poll_agent: ureq::Agent,
    event_agent: ureq::Agent,
    short_agent: ureq::Agent,
}

impl std::fmt::Debug for GatewayClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayClient")
            .field("base", &self.base)
            .field("token", &"***")
            .finish()
    }
}

impl GatewayClient {
    /// Builds the client from the resolved config; `None` when the gateway URL
    /// or the token is missing.
    pub fn new(config: &MobileConfig) -> Option<Self> {
        let base = config.gateway_url()?;
        let token = config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())?
            .to_string();
        Some(Self::with(base, token))
    }

    pub fn with(base: String, token: String) -> Self {
        let resolver = Arc::new(ResilientResolver::default());
        let build = |read_secs: u64, write_secs: u64| {
            ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(5))
                .timeout_read(Duration::from_secs(read_secs))
                .timeout_write(Duration::from_secs(write_secs))
                // Never forward the Authorization header to a redirect target.
                .redirects(0)
                .resolver(SharedResolver(Arc::clone(&resolver)))
                .user_agent(&format!("Zerith-Mobile/{}", zerith_core::VERSION))
                .build()
        };
        Self {
            base: base.trim_end_matches('/').to_string(),
            token,
            poll_agent: build(40, 15),
            event_agent: build(15, 15),
            short_agent: build(15, 10),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn token(&self) -> &str {
        &self.token
    }

    fn get(&self, agent: &ureq::Agent, path: &str) -> HttpResult {
        let url = self.endpoint(path);
        let response = agent
            .get(&url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Accept", "application/json")
            .call();
        match response {
            Ok(resp) => HttpResult::Ok {
                status: resp.status(),
                body: resp.into_string().unwrap_or_default(),
            },
            Err(ureq::Error::Status(status, resp)) => HttpResult::Status {
                status,
                body: resp.into_string().unwrap_or_default(),
            },
            Err(ureq::Error::Transport(t)) => HttpResult::Transport(t.to_string()),
        }
    }

    fn post(&self, agent: &ureq::Agent, path: &str, body: &Value) -> HttpResult {
        let url = self.endpoint(path);
        let payload = body.to_string();
        let response = agent
            .post(&url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json")
            .set("Accept", "application/json")
            .send_string(&payload);
        match response {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.into_string().unwrap_or_default();
                HttpResult::Ok { status, body }
            }
            Err(ureq::Error::Status(status, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                HttpResult::Status { status, body }
            }
            Err(ureq::Error::Transport(t)) => HttpResult::Transport(t.to_string()),
        }
    }

    /// `POST /agent/poll`: long-polls for commands.
    pub fn poll(&self, wait_ms: u32, agent: &AgentIdentity) -> Result<PollResponse, PollError> {
        let body = json!({
            "agent": { "name": agent.name, "platform": agent.platform, "version": agent.version },
            "waitMs": wait_ms,
        });
        let fail = |status: Option<u16>, raw: String| PollError {
            status,
            auth: matches!(status, Some(401 | 403)),
            message: safe_message(&raw, &self.token),
        };
        match self.post(&self.poll_agent, "/agent/poll", &body) {
            HttpResult::Ok { status, body } if (200..300).contains(&status) => {
                let parsed: PollResponse = serde_json::from_str(&body).map_err(|e| {
                    fail(
                        Some(status),
                        format!("resposta inválida do gateway em /agent/poll: {e}"),
                    )
                })?;
                Ok(parsed)
            }
            HttpResult::Ok { status, body } => Err(fail(
                Some(status),
                format!("gateway respondeu {}", gateway_error_text(status, &body)),
            )),
            HttpResult::Status { status, body } => Err(fail(
                Some(status),
                format!("gateway respondeu {}", gateway_error_text(status, &body)),
            )),
            HttpResult::Transport(t) => {
                Err(fail(None, format!("falha de rede: {}", ellipsize(&t, 200))))
            }
        }
    }

    /// `POST /agent/events`: publishes one turn event. The gateway assigns the
    /// stream's `seq`; a 409 means the turn is already terminal there.
    pub fn publish_event(&self, turn_id: &str, ev: &Event) -> PublishOutcome {
        let body = ev.gateway_body(turn_id);
        match self.post(&self.event_agent, "/agent/events", &body) {
            HttpResult::Ok { status, body } | HttpResult::Status { status, body } => {
                classify_publish(status, &body, &self.token)
            }
            HttpResult::Transport(t) => PublishOutcome::Retry(safe_message(
                &format!("falha de rede: {}", ellipsize(&t, 200)),
                &self.token,
            )),
        }
    }

    /// `POST /agent/events/batch`: publishes several turn events in one HTTP
    /// round trip, preserving order. Gateways without this route answer 404,
    /// which the connector maps to `Unsupported` and falls back to one-by-one.
    pub fn publish_events_batch(&self, events: &[(String, &Event)]) -> BatchOutcome {
        let arr: Vec<Value> = events
            .iter()
            .map(|(turn_id, ev)| ev.gateway_body(turn_id))
            .collect();
        let body = json!({ "events": arr });
        match self.post(&self.event_agent, "/agent/events/batch", &body) {
            HttpResult::Ok { status, body } | HttpResult::Status { status, body } => {
                if status == 404 || status == 405 {
                    return BatchOutcome::Unsupported;
                }
                if (200..300).contains(&status) {
                    BatchOutcome::Delivered
                } else if status == 409 {
                    BatchOutcome::AlreadyTerminal
                } else if (400..500).contains(&status) && !matches!(status, 401 | 403 | 408 | 429) {
                    BatchOutcome::Rejected(safe_message(
                        &gateway_error_text(status, &body),
                        &self.token,
                    ))
                } else {
                    BatchOutcome::Retry(safe_message(
                        &gateway_error_text(status, &body),
                        &self.token,
                    ))
                }
            }
            HttpResult::Transport(t) => BatchOutcome::Retry(safe_message(
                &format!("falha de rede: {}", ellipsize(&t, 200)),
                &self.token,
            )),
        }
    }

    /// `POST /agent/respond`: returns the local handler's answer to the
    /// gateway. Best effort: the gateway answers 204 even for unknown ids.
    pub fn respond(
        &self,
        id: &str,
        status: u16,
        headers: &[(String, String)],
        body: &str,
    ) -> Result<(), String> {
        let mut map = Map::new();
        map.insert("id".into(), Value::String(id.to_string()));
        map.insert("status".into(), json!(status));
        let mut h = Map::new();
        for (k, v) in headers {
            let lk = k.to_ascii_lowercase();
            // Only the allowlisted headers the gateway expects from the PC.
            if lk == "content-type" || lk == "cache-control" || lk.starts_with("x-zerith-") {
                h.insert(lk, Value::String(v.clone()));
            }
        }
        map.insert("headers".into(), Value::Object(h));
        map.insert("body".into(), Value::String(body.to_string()));
        let payload = Value::Object(map);
        match self.post(&self.event_agent, "/agent/respond", &payload) {
            HttpResult::Ok { status, .. } | HttpResult::Status { status, .. }
                if (200..300).contains(&status) =>
            {
                Ok(())
            }
            HttpResult::Ok { status, body } | HttpResult::Status { status, body } => {
                Err(safe_message(
                    &format!("gateway respondeu {}", gateway_error_text(status, &body)),
                    &self.token,
                ))
            }
            HttpResult::Transport(t) => Err(safe_message(
                &format!("falha de rede: {}", ellipsize(&t, 200)),
                &self.token,
            )),
        }
    }

    /// `POST /v1/pairing-codes` (Bearer of the agent).
    pub fn request_pairing(&self) -> Result<PairingCode, String> {
        match self.post(&self.short_agent, "/v1/pairing-codes", &json!({})) {
            HttpResult::Ok { status, body } | HttpResult::Status { status, body }
                if (200..300).contains(&status) =>
            {
                let mut p: PairingCode = serde_json::from_str(&body).map_err(|e| {
                    format!("resposta inválida do gateway em /v1/pairing-codes: {e}")
                })?;
                if p.gateway_url.trim().is_empty() {
                    p.gateway_url = self.base.clone();
                }
                if p.code.trim().is_empty() {
                    return Err("o gateway devolveu um código de pareamento vazio".to_string());
                }
                Ok(p)
            }
            HttpResult::Ok { status, body } | HttpResult::Status { status, body } => {
                Err(gateway_error_text(status, &body))
            }
            HttpResult::Transport(t) => Err(format!(
                "não foi possível contatar o gateway: {}",
                ellipsize(&t, 200)
            )),
        }
    }

    /// `GET /agent/devices` (Bearer of the agent): public list of paired phones.
    /// Older gateways without this route return `404`, mapped to `supported: false`.
    pub fn list_devices(&self) -> Result<Value, String> {
        match self.get(&self.short_agent, "/agent/devices") {
            HttpResult::Ok { status, body } | HttpResult::Status { status, body }
                if (200..300).contains(&status) =>
            {
                let mut v: Value = serde_json::from_str(&body)
                    .map_err(|e| format!("resposta inválida do gateway em /agent/devices: {e}"))?;
                if v.get("supported").is_none() {
                    v["supported"] = json!(true);
                }
                Ok(v)
            }
            HttpResult::Status { status: 404, .. } => Ok(json!({
                "devices": [],
                "supported": false,
            })),
            HttpResult::Ok { status, body } | HttpResult::Status { status, body } => {
                Err(gateway_error_text(status, &body))
            }
            HttpResult::Transport(t) => Err(format!(
                "não foi possível contatar o gateway: {}",
                ellipsize(&t, 200)
            )),
        }
    }
}

/// Classifies a `/agent/events` answer: 2xx delivered; 409 already terminal
/// (treated as success and not retried); other 4xx rejected (not retried);
/// 401/403/408/429/5xx retried.
fn classify_publish(status: u16, body: &str, token: &str) -> PublishOutcome {
    if (200..300).contains(&status) {
        PublishOutcome::Delivered
    } else if status == 409 {
        PublishOutcome::AlreadyTerminal
    } else if (400..500).contains(&status) && !matches!(status, 401 | 403 | 408 | 429) {
        PublishOutcome::Rejected(safe_message(&gateway_error_text(status, body), token))
    } else {
        PublishOutcome::Retry(safe_message(&gateway_error_text(status, body), token))
    }
}

#[derive(Debug)]
pub enum PublishOutcome {
    Delivered,
    AlreadyTerminal,
    Rejected(String),
    Retry(String),
}

#[derive(Debug)]
pub enum BatchOutcome {
    Delivered,
    AlreadyTerminal,
    Unsupported,
    Rejected(String),
    Retry(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCode {
    pub code: String,
    pub expires_at: i64,
    #[serde(default)]
    pub expires_in: u64,
    #[serde(default)]
    pub gateway_url: String,
}

/// Calls `POST {gateway}/v1/pairing-codes` with the configured agent and
/// returns the gateway's answer (the caller builds the deep link).
pub fn request_pairing(config: &MobileConfig) -> Result<PairingCode, String> {
    let client = GatewayClient::new(config)
        .ok_or_else(|| "gateway/token do agente não configurados".to_string())?;
    client.request_pairing()
}

pub fn list_devices(config: &MobileConfig) -> Result<Value, String> {
    let client = GatewayClient::new(config)
        .ok_or_else(|| "gateway/token do agente não configurados".to_string())?;
    client.list_devices()
}

/// Identity sent in `/agent/poll`.
#[derive(Debug, Clone)]
pub struct AgentIdentity {
    pub name: String,
    pub platform: String,
    pub version: String,
}

impl AgentIdentity {
    pub fn from_config(config: &MobileConfig) -> Self {
        Self {
            name: config.agent_name(),
            platform: crate::config::platform_tag(),
            version: zerith_core::VERSION.to_string(),
        }
    }
}

/// A command forwarded by the gateway.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentCommand {
    pub id: String,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
}

/// Response of `POST /agent/poll`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PollResponse {
    #[serde(default)]
    pub commands: Vec<AgentCommand>,
    #[serde(default, rename = "serverTime")]
    pub server_time: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PollError {
    pub status: Option<u16>,
    pub auth: bool,
    pub message: String,
}

// ---------------------------------------------------------------------------
// Forwarding a gateway command to the local API
// ---------------------------------------------------------------------------

/// Calls the local API over loopback HTTP (same routes the app would use) and
/// returns `(status, headers, body)` ready for `/agent/respond`.
struct LocalForwarder {
    base: String,
    agent: ureq::Agent,
}

impl LocalForwarder {
    fn new(base: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout_read(Duration::from_secs(60))
            .timeout_write(Duration::from_secs(20))
            .redirects(0)
            .build();
        Self {
            base: base.trim_end_matches('/').to_string(),
            agent,
        }
    }

    fn forward(&self, cmd: &AgentCommand) -> (u16, Vec<(String, String)>, String) {
        let json_error =
            |status: u16, code: &str, error: &str| -> (u16, Vec<(String, String)>, String) {
                let body = json!({"error": error, "code": code}).to_string();
                (
                    status,
                    vec![(
                        "content-type".to_string(),
                        "application/json; charset=utf-8".to_string(),
                    )],
                    body,
                )
            };
        // Only /v1/* paths on the local API are forwarded; nothing else.
        if !cmd.path.starts_with("/v1/") || cmd.path.contains(['\r', '\n', ' ']) {
            return json_error(400, "bad_request", "comando do gateway com path inválido");
        }
        let method = if cmd.method.trim().is_empty() {
            "GET".to_string()
        } else {
            cmd.method.trim().to_ascii_uppercase()
        };
        if !matches!(method.as_str(), "GET" | "POST" | "PATCH" | "DELETE") {
            return json_error(
                405,
                "method_not_allowed",
                "método não permitido na API local",
            );
        }
        let url = format!("{}{}", self.base, cmd.path);
        let mut req = self
            .agent
            .request(&method, &url)
            .set("Accept", "application/json");
        for (k, v) in &cmd.headers {
            let lk = k.to_ascii_lowercase();
            if lk == "content-type" || lk == "accept" || lk.starts_with("x-zerith-") {
                req = req.set(k, v);
            }
        }
        let body = cmd.body.clone().unwrap_or_default();
        let response =
            if matches!(method.as_str(), "GET") || (method == "DELETE" && body.is_empty()) {
                req.call()
            } else {
                if !cmd
                    .headers
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("content-type"))
                {
                    req = req.set("Content-Type", "application/json");
                }
                req.send_string(&body)
            };
        let finish = |resp: ureq::Response| -> (u16, Vec<(String, String)>, String) {
            let status = resp.status();
            let mut headers = Vec::new();
            if let Some(ct) = resp.header("content-type") {
                headers.push(("content-type".to_string(), ct.to_string()));
            }
            if let Some(cc) = resp.header("cache-control") {
                headers.push(("cache-control".to_string(), cc.to_string()));
            }
            let body = resp.into_string().unwrap_or_default();
            (status, headers, body)
        };
        match response {
            Ok(resp) => finish(resp),
            Err(ureq::Error::Status(_, resp)) => finish(resp),
            Err(ureq::Error::Transport(t)) => json_error(
                502,
                "local_backend_unavailable",
                &format!(
                    "falha ao chamar a API local: {}",
                    ellipsize(&t.to_string(), 160)
                ),
            ),
        }
    }
}

fn dispatch_command(
    client: Arc<GatewayClient>,
    forwarder: Arc<LocalForwarder>,
    cmd: AgentCommand,
) -> bool {
    let id = cmd.id.clone();
    let method = cmd.method.to_ascii_uppercase();
    let path: String = cmd.path.chars().take(200).collect();
    if id.is_empty() {
        return false;
    }
    let (status, headers, body) = forwarder.forward(&cmd);
    if let Err(e) = client.respond(&id, status, &headers, &body) {
        eprintln!("zerith mobile: falha ao responder o comando {method} {path} ao gateway: {e}");
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Connector threads
// ---------------------------------------------------------------------------

/// Tunables of the connector (production defaults; tests shorten them).
#[derive(Debug, Clone)]
pub struct ConnectorOptions {
    /// `waitMs` sent in `/agent/poll` (gateway clamps to 25 s).
    pub wait_ms: u32,
    pub poll_backoff_ms: u64,
    pub poll_backoff_max_ms: u64,
    pub event_backoff_ms: u64,
    pub event_backoff_max_ms: u64,
    /// Pause after a poll that returned without commands (avoids a hot loop
    /// against a gateway that answers immediately instead of long-polling).
    pub idle_pause_ms: u64,
}

impl Default for ConnectorOptions {
    fn default() -> Self {
        Self {
            wait_ms: crate::config::DEFAULT_GATEWAY_WAIT_MS,
            poll_backoff_ms: 500,
            poll_backoff_max_ms: 15_000,
            event_backoff_ms: 300,
            event_backoff_max_ms: 5_000,
            idle_pause_ms: 10,
        }
    }
}

/// Handle of the running connector. Dropping it (or calling [`Self::stop`])
/// stops both threads.
pub struct ConnectorHandle {
    stop: Arc<AtomicBool>,
    outbox: Arc<EventOutbox>,
    threads: Vec<std::thread::JoinHandle<()>>,
    stopped: bool,
}

impl ConnectorHandle {
    /// Signals stop, closes the outbox and joins the threads.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.stop.store(true, Ordering::SeqCst);
        self.outbox.close();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }

    /// Whether the connector is still running (diagnostics/tests).
    pub fn is_running(&self) -> bool {
        self.threads.iter().any(|t| !t.is_finished())
    }
}

impl Drop for ConnectorHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn interruptible_sleep(stop: &AtomicBool, ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while !stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(25)));
    }
}

/// Starts the gateway connector for `hub`: a poll thread and an event
/// publisher thread. `local_base` is the loopback URL of this same server
/// (e.g. `http://127.0.0.1:8787`) used to execute forwarded commands.
pub fn start_connector(
    hub: &MobileHub,
    local_base: &str,
    options: ConnectorOptions,
) -> Result<ConnectorHandle, String> {
    let client = Arc::new(GatewayClient::new(&hub.config).ok_or_else(|| {
        "conector de gateway não configurado (gateway e token são obrigatórios)".to_string()
    })?);
    let outbox = hub
        .outbox
        .clone()
        .ok_or_else(|| "outbox de eventos indisponível".to_string())?;
    let status = hub.connector.clone();
    let forwarder = Arc::new(LocalForwarder::new(local_base));
    let identity = AgentIdentity::from_config(&hub.config);
    let stop = Arc::new(AtomicBool::new(false));

    let poll_options = options.clone();
    let poll_thread = {
        let client = client.clone();
        let stop = stop.clone();
        let status = status.clone();
        let forwarder = forwarder.clone();
        std::thread::Builder::new()
            .name("zerith-gw-poll".into())
            .spawn(move || poll_loop(client, forwarder, status, stop, identity, poll_options))
            .map_err(|e| format!("não foi possível iniciar a thread de poll do gateway: {e}"))?
    };
    let events_thread = {
        let client = client.clone();
        let stop = stop.clone();
        let status = status.clone();
        let outbox = outbox.clone();
        let options = options.clone();
        std::thread::Builder::new()
            .name("zerith-gw-events".into())
            .spawn(move || events_loop(client, outbox, status, stop, options))
            .map_err(|e| format!("não foi possível iniciar a thread de eventos do gateway: {e}"))?
    };

    Ok(ConnectorHandle {
        stop,
        outbox,
        threads: vec![poll_thread, events_thread],
        stopped: false,
    })
}

fn poll_loop(
    client: Arc<GatewayClient>,
    forwarder: Arc<LocalForwarder>,
    status: Arc<ConnectorStatus>,
    stop: Arc<AtomicBool>,
    identity: AgentIdentity,
    options: ConnectorOptions,
) {
    let base_ms = options.poll_backoff_ms.max(10);
    let max_ms = options.poll_backoff_max_ms.max(base_ms);
    let mut backoff = base_ms;
    let mut ever_online = false;
    let mut logged_offline = false;
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match client.poll(options.wait_ms, &identity) {
            Ok(resp) => {
                // First success: online; after a failure: reconnected.
                let _reconnected = status.mark_online();
                if !ever_online {
                    eprintln!(
                        "zerith mobile: conector online no gateway {} (agente {:?})",
                        client.base_url(),
                        identity.name
                    );
                    ever_online = true;
                } else if logged_offline {
                    eprintln!(
                        "zerith mobile: conector reconectado ao gateway {}",
                        client.base_url()
                    );
                }
                logged_offline = false;
                backoff = base_ms;
                let had_commands = !resp.commands.is_empty();
                for cmd in resp.commands {
                    // Each command runs on its own thread: a slow turn start or
                    // session read never blocks the poll loop or other commands.
                    let client = client.clone();
                    let forwarder = forwarder.clone();
                    let _ = std::thread::Builder::new()
                        .name("zerith-gw-cmd".into())
                        .spawn(move || {
                            dispatch_command(client, forwarder, cmd);
                        });
                }
                if !had_commands && options.idle_pause_ms > 0 {
                    interruptible_sleep(&stop, options.idle_pause_ms);
                }
            }
            Err(err) => {
                let msg = safe_message(&err.message, client.token());
                status.mark_offline(&msg);
                // Exponential backoff, capped by `poll_backoff_max_ms`: a bad
                // token or a gateway that is down is retried, never hammered.
                let delay = backoff;
                if !logged_offline {
                    eprintln!(
                        "zerith mobile: conector offline: {msg} — reconectando em {} ms",
                        delay
                    );
                } else {
                    eprintln!(
                        "zerith mobile: conector offline: {msg} — nova tentativa em {} ms",
                        delay
                    );
                }
                logged_offline = true;
                interruptible_sleep(&stop, delay);
                backoff = (backoff.saturating_mul(2)).min(max_ms);
            }
        }
    }
    eprintln!("zerith mobile: thread de poll do gateway encerrada");
}

fn events_loop(
    client: Arc<GatewayClient>,
    outbox: Arc<EventOutbox>,
    status: Arc<ConnectorStatus>,
    stop: Arc<AtomicBool>,
    options: ConnectorOptions,
) {
    let base_ms = options.event_backoff_ms.max(10);
    let max_ms = options.event_backoff_max_ms.max(base_ms);
    let mut delay = base_ms;
    while !stop.load(Ordering::SeqCst) {
        let Some((batch, total_raw)) =
            outbox.front_batch(Duration::from_millis(250), 32, 64 * 1024, 4096)
        else {
            continue;
        };
        let refs: Vec<(String, &Event)> = batch
            .iter()
            .map(|(ev, _)| (ev.turn_id.clone(), &ev.event))
            .collect();
        let batch_terminal = batch
            .last()
            .is_some_and(|(ev, _)| crate::types::is_terminal_kind(&ev.event.kind));
        match client.publish_events_batch(&refs) {
            BatchOutcome::Delivered => {
                outbox.pop_n(total_raw);
                for _ in 0..batch.len() {
                    status.note_event_delivered();
                }
                delay = base_ms;
                if batch_terminal {
                    if let Some((ev, _)) = batch.last() {
                        eprintln!(
                            "zerith mobile: lote com evento terminal {} do turno {} entregue ao gateway ({} eventos)",
                            ev.event.kind, ev.turn_id, total_raw
                        );
                    }
                }
            }
            BatchOutcome::AlreadyTerminal => {
                outbox.pop_n(total_raw);
                eprintln!(
                    "zerith mobile: gateway já considerava {} turno(s) do lote finalizados; lote descartado",
                    batch.len()
                );
                delay = base_ms;
            }
            BatchOutcome::Unsupported => {
                // Gateway antigo sem /agent/events/batch: publica em ordem,
                // um a um, removendo do outbox só o que foi aceito.
                let mut saw_retry = false;
                for (ev, count) in &batch {
                    let terminal = crate::types::is_terminal_kind(&ev.event.kind);
                    match client.publish_event(&ev.turn_id, &ev.event) {
                        PublishOutcome::Delivered => {
                            outbox.pop_n(*count);
                            status.note_event_delivered();
                            if terminal {
                                eprintln!(
                                    "zerith mobile: evento terminal {} do turno {} entregue ao gateway",
                                    ev.event.kind, ev.turn_id
                                );
                            }
                        }
                        PublishOutcome::AlreadyTerminal => {
                            outbox.pop_n(*count);
                            eprintln!(
                                "zerith mobile: gateway já considerava o turno {} finalizado; evento {} descartado",
                                ev.turn_id, ev.event.kind
                            );
                        }
                        PublishOutcome::Rejected(reason) => {
                            outbox.pop_n(*count);
                            let msg = safe_message(
                                &format!(
                                    "evento {} do turno {} recusado pelo gateway: {reason}",
                                    ev.event.kind, ev.turn_id
                                ),
                                client.token(),
                            );
                            status.note_error(&msg);
                            eprintln!("zerith mobile: {msg}");
                        }
                        PublishOutcome::Retry(reason) => {
                            let msg = safe_message(
                                &format!(
                                    "falha ao publicar evento {} do turno {}: {reason}",
                                    ev.event.kind, ev.turn_id
                                ),
                                client.token(),
                            );
                            status.note_error(&msg);
                            eprintln!(
                                "zerith mobile: {msg} — nova tentativa em {delay} ms ({} eventos pendentes)",
                                outbox.len()
                            );
                            saw_retry = true;
                            break;
                        }
                    }
                }
                if saw_retry {
                    interruptible_sleep(&stop, delay);
                    delay = (delay.saturating_mul(2)).min(max_ms);
                } else {
                    delay = base_ms;
                }
            }
            BatchOutcome::Rejected(reason) => {
                outbox.pop_n(total_raw);
                let msg = safe_message(
                    &format!(
                        "lote de {} eventos recusado pelo gateway: {reason}",
                        batch.len()
                    ),
                    client.token(),
                );
                status.note_error(&msg);
                eprintln!("zerith mobile: {msg}");
                delay = base_ms;
            }
            BatchOutcome::Retry(reason) => {
                let msg = safe_message(
                    &format!(
                        "falha ao publicar lote de {} eventos: {reason}",
                        batch.len()
                    ),
                    client.token(),
                );
                status.note_error(&msg);
                eprintln!(
                    "zerith mobile: {msg} — nova tentativa em {delay} ms ({} eventos pendentes)",
                    outbox.len()
                );
                interruptible_sleep(&stop, delay);
                delay = (delay.saturating_mul(2)).min(max_ms);
            }
        }
    }
    eprintln!("zerith mobile: thread de eventos do gateway encerrada");
}

/// Publishes an event to the gateway through a one-off client (used by tests
/// and diagnostics; the running connector drains the outbox itself).
#[allow(dead_code)]
pub fn publish_one(client: &GatewayClient, turn_id: &str, ev: &Event) -> PublishOutcome {
    client.publish_event(turn_id, ev)
}

/// Exposed for tests: protocol version reported in the agent identity.
pub const AGENT_PROTOCOL: u32 = PROTOCOL_VERSION;

/// Event currently at the head of an outbox + its age (diagnostics/tests).
#[allow(dead_code)]
pub fn outbox_head(outbox: &EventOutbox) -> Option<PublishedEvent> {
    outbox.front_wait(Duration::from_millis(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn publish_answers_are_classified_per_the_contract() {
        assert!(matches!(
            classify_publish(202, "", "t"),
            PublishOutcome::Delivered
        ));
        assert!(matches!(
            classify_publish(200, "", "t"),
            PublishOutcome::Delivered
        ));
        assert!(matches!(
            classify_publish(409, r#"{"code":"turn_already_terminal"}"#, "t"),
            PublishOutcome::AlreadyTerminal
        ));
        for retry in [401, 403, 408, 429, 500, 502, 503] {
            assert!(
                matches!(classify_publish(retry, "x", "t"), PublishOutcome::Retry(_)),
                "{retry}"
            );
        }
        for rejected in [400, 404, 413, 422] {
            assert!(
                matches!(
                    classify_publish(rejected, "x", "t"),
                    PublishOutcome::Rejected(_)
                ),
                "{rejected}"
            );
        }
    }

    #[test]
    fn error_texts_never_echo_the_token_or_huge_bodies() {
        let token = "agent-token-super-secreto-123";
        let msg = safe_message(&format!("falha com {token} no meio"), token);
        assert!(!msg.contains(token), "{msg}");
        assert!(msg.contains("***"));
        let huge = "x".repeat(5000);
        let msg = safe_message(&huge, token);
        assert!(msg.chars().count() <= 300);
        assert_eq!(
            gateway_error_text(
                503,
                r#"{"error":"Computador offline","code":"agent_offline"}"#
            ),
            "HTTP 503: Computador offline (agent_offline)"
        );
        assert_eq!(gateway_error_text(500, "não é json"), "HTTP 500");
    }

    #[test]
    fn agent_token_is_not_in_debug_output() {
        let c = GatewayClient::with("https://gw.example".into(), "tok-1234567890".into());
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("tok-1234567890"), "{dbg}");
        assert!(dbg.contains("***"));
        assert_eq!(c.endpoint("/agent/poll"), "https://gw.example/agent/poll");
        assert_eq!(c.base_url(), "https://gw.example");
        // Config with trailing slashes never produces `//agent/poll`.
        let c2 = GatewayClient::with("https://gw.example///".into(), "t".into());
        assert_eq!(c2.endpoint("/agent/poll"), "https://gw.example/agent/poll");
    }

    #[test]
    fn connector_status_tracks_online_reconnects_and_errors() {
        let cfg = MobileConfig {
            gateway: Some("https://gw.example".into()),
            token: Some("t".into()),
            name: Some("PC-Teste".into()),
            ..Default::default()
        };
        let st = ConnectorStatus::new(&cfg);
        let snap = st.snapshot();
        assert!(snap.configured);
        assert!(!snap.online);
        assert_eq!(snap.gateway.as_deref(), Some("https://gw.example"));
        assert_eq!(snap.agent_name, "PC-Teste");
        assert!(st.mark_online(), "primeira conexão");
        assert!(st.is_online());
        assert_eq!(st.snapshot().reconnects, 0);
        st.mark_offline("timeout");
        let snap = st.snapshot();
        assert!(!snap.online);
        assert_eq!(snap.last_error.as_deref(), Some("timeout"));
        assert!(snap.last_ok_at.is_some());
        assert!(st.mark_online(), "reconexão");
        let snap = st.snapshot();
        assert_eq!(snap.reconnects, 1);
        assert_eq!(snap.last_error, None);
        // A second successful poll while online is not a reconnect.
        assert!(!st.mark_online());
        assert_eq!(st.snapshot().reconnects, 1);
        st.note_event_delivered();
        st.note_event_delivered();
        assert_eq!(st.snapshot().events_sent, 2);
        assert!(st.snapshot().last_event_at.is_some());
        // Non-fatal error does not flip the online flag.
        st.note_error("evento recusado");
        assert!(st.is_online());
        assert_eq!(st.snapshot().last_error.as_deref(), Some("evento recusado"));
    }

    #[test]
    fn pairing_code_parses_the_gateway_answer() {
        let p: PairingCode = serde_json::from_value(json!({
            "code": "ABCD-EFGH", "expiresAt": 1797537573211i64, "expiresIn": 300,
            "gatewayUrl": "https://gw.example:8443"
        }))
        .unwrap();
        assert_eq!(p.code, "ABCD-EFGH");
        assert_eq!(p.expires_at, 1797537573211);
        assert_eq!(p.expires_in, 300);
        assert_eq!(p.gateway_url, "https://gw.example:8443");
    }

    #[test]
    fn poll_response_parses_commands_with_optional_fields() {
        let r: PollResponse = serde_json::from_value(json!({
            "commands": [
                {"id": "c1", "method": "GET", "path": "/v1/health", "headers": {"accept": "application/json"}, "body": ""},
                {"id": "c2", "path": "/v1/sessions"}
            ],
            "serverTime": 1797537573211i64
        }))
        .unwrap();
        assert_eq!(r.commands.len(), 2);
        assert_eq!(r.commands[0].id, "c1");
        assert_eq!(r.commands[0].method, "GET");
        assert_eq!(r.commands[0].path, "/v1/health");
        assert_eq!(
            r.commands[0].headers.get("accept").map(String::as_str),
            Some("application/json")
        );
        assert_eq!(r.commands[1].method, "");
        assert!(r.commands[1].body.is_none());
        assert_eq!(r.server_time, Some(1797537573211));
        let empty: PollResponse =
            serde_json::from_value(json!({"commands": [], "serverTime": 1})).unwrap();
        assert!(empty.commands.is_empty());
    }

    #[test]
    fn interruptible_sleep_stops_early_when_asked() {
        let stop = AtomicBool::new(true);
        let t = Instant::now();
        interruptible_sleep(&stop, 5_000);
        assert!(t.elapsed() < Duration::from_millis(200));
        let stop = AtomicBool::new(false);
        let t = Instant::now();
        interruptible_sleep(&stop, 60);
        assert!(t.elapsed() >= Duration::from_millis(50));
    }

    #[test]
    fn parses_embedded_ip_for_sslip_and_nip_hosts() {
        assert_eq!(
            parse_embedded_ip_host("zerith.179.108.156.6.sslip.io"),
            Some(Ipv4Addr::new(179, 108, 156, 6))
        );
        assert_eq!(
            parse_embedded_ip_host("zerith-179-108-156-6.sslip.io"),
            Some(Ipv4Addr::new(179, 108, 156, 6))
        );
        assert_eq!(
            parse_embedded_ip_host("api.10.0.0.1.nip.io."),
            Some(Ipv4Addr::new(10, 0, 0, 1))
        );
        assert_eq!(
            parse_embedded_ip_host("192-168-1-20.nip.io"),
            Some(Ipv4Addr::new(192, 168, 1, 20))
        );
        assert_eq!(parse_embedded_ip_host("999.108.156.6.sslip.io"), None);
        assert_eq!(parse_embedded_ip_host("gateway.example.com"), None);
    }

    #[test]
    fn resilient_resolver_uses_cache_and_sslip_fallback() {
        let resolver = ResilientResolver::default();
        let cached_addr: SocketAddr = "203.0.113.10:443".parse().unwrap();
        resolver
            .cache
            .lock()
            .unwrap()
            .insert("gw.invalid:443".into(), vec![cached_addr]);
        assert_eq!(resolver.fallback("gw.invalid:443"), Some(vec![cached_addr]));
        assert_eq!(
            resolver.fallback("zerith.179.108.156.6.sslip.io:443"),
            Some(vec!["179.108.156.6:443".parse().unwrap()])
        );
        assert_eq!(resolver.fallback("unknown.invalid:443"), None);
    }
}
