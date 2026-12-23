//! The OpenAI-compatible path used by Zerith's native multi-provider gateway,
//! and the `Client` that routes to the Anthropic module when the protocol says
//! so.
//!
//! `ureq` is blocking on purpose: the CLI probes an endpoint synchronously and
//! the agent loop calls this from a worker thread. No async runtime in a
//! harness that does not need one.

use crate::config::{AuthMode, OAuthTool, Protocol, ProviderConfig, ProviderKind};
use crate::retry::{self, map_err, RetryPolicy};
use crate::stream::OpenAiStream;
use crate::{Cancel, ChatRequest, ProviderError, Result, Role, StreamEvent, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// The provider reported no usage and these are Zerith's own estimate
    /// (`estimate_tokens`), not billed counts (Muse).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimated: bool,
}

/// What `test connection` reports. Latency is measured locally, not taken from
/// the server, so it includes the network instead of hiding it.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub ok: bool,
    pub status: u16,
    pub latency_ms: u64,
    pub models: Vec<String>,
    /// Optional human-readable names returned alongside `id` by `/models`
    /// (for example OpenCode Go: `deepseek-v4.1-flash` -> `DeepSeek V4.1 Flash 1214`).
    pub model_names: std::collections::BTreeMap<String, String>,
    pub detail: String,
}

pub struct Client {
    cfg: ProviderConfig,
    agent: ureq::Agent,
    retry: RetryPolicy,
}

#[derive(Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

fn parse_models_with_names(
    body: &str,
) -> (Vec<String>, std::collections::BTreeMap<String, String>) {
    let Ok(parsed) = serde_json::from_str::<ModelsResponse>(body) else {
        return (Vec::new(), std::collections::BTreeMap::new());
    };
    let mut ids = Vec::with_capacity(parsed.data.len());
    let mut names = std::collections::BTreeMap::new();
    for entry in parsed.data {
        let label = entry
            .name
            .or(entry.display_name)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s != &entry.id);
        if let Some(l) = label {
            names.insert(entry.id.clone(), l);
        }
        ids.push(entry.id);
    }
    (ids, names)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Completion {
    pub text: String,
    pub reasoning: Option<String>,
    pub usage: Option<Usage>,
    pub finish_reason: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thinking_blocks: Vec<serde_json::Value>,
}

/// Reuses HTTP/TLS connection pools across turns and steps for each timeout bucket.
pub fn pooled_agent(timeout_ms: u64) -> ureq::Agent {
    static POOL: OnceLock<Mutex<HashMap<u64, ureq::Agent>>> = OnceLock::new();
    let pool = POOL.get_or_init(Default::default);
    let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.get(&timeout_ms) {
        return existing.clone();
    }
    // Connect and per-read timeouts, never a total one: in ureq 2 a total
    // timeout covers the body too, and would cut a long stream that is
    // still producing tokens. A read that stalls this long is a dead peer.
    let t = Duration::from_millis(timeout_ms);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(t.min(Duration::from_secs(30)))
        .timeout_read(t)
        .timeout_write(t)
        .max_idle_connections(32)
        .max_idle_connections_per_host(8)
        .build();
    if guard.len() >= 16 {
        guard.clear();
    }
    guard.insert(timeout_ms, agent.clone());
    agent
}

/// The opencode Console (Zen, Go) on `opencode.ai` or a subdomain of it.
fn is_opencode(base_url: &str) -> bool {
    let rest = base_url.split_once("://").map_or(base_url, |(_, r)| r);
    let host = rest.split(['/', ':', '?']).next().unwrap_or("");
    host.eq_ignore_ascii_case("opencode.ai") || host.to_ascii_lowercase().ends_with(".opencode.ai")
}

/// What opencode Go asks of a client (opencode.ai/v2/docs/console/go, "Where
/// can I use it?"): its own user agent and a stable `x-opencode-session` per
/// conversation, or it answers 400. Same header opencode itself sends
/// (anomalyco/opencode, MIT, `packages/core/src/session/model-request.ts`);
/// the id is this turn's session, set by the runtime for billion-context.
/// Outside a turn, one id per process, like Hermes' one-shot fallback.
fn opencode_headers(h: &mut BTreeMap<String, String>) {
    static ONESHOT: OnceLock<String> = OnceLock::new();
    let session = crate::bili::conversation_id()
        .unwrap_or_else(|| ONESHOT.get_or_init(crate::oauth::random_state).clone());
    h.insert("x-opencode-session".into(), session);
    h.insert(
        "user-agent".into(),
        concat!("zerith/", env!("CARGO_PKG_VERSION")).into(),
    );
}

impl Client {
    /// Building a client only needs an endpoint: `GET /models` is usually
    /// public, and requiring a key first would hide a working local server.
    /// The key is demanded where it is actually spent, in `complete`/`stream`.
    pub fn new(cfg: ProviderConfig) -> Result<Self> {
        if cfg.base_url.trim().is_empty() {
            return Err(ProviderError::NoEndpoint);
        }
        let agent = pooled_agent(cfg.timeout_ms);
        Ok(Self {
            cfg,
            agent,
            retry: RetryPolicy::default(),
        })
    }

    /// Replaces the retry policy (tests use a fast one, hosts may disable it).
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    pub fn config(&self) -> &ProviderConfig {
        &self.cfg
    }

    pub fn retry_policy(&self) -> RetryPolicy {
        self.retry
    }

    pub(crate) fn endpoint(&self, path: &str) -> String {
        format!("{}/{}", self.cfg.base_url.trim_end_matches('/'), path)
    }

    fn request(&self, url: &str) -> ureq::Request {
        self.authored(self.agent.get(url))
    }

    /// Applies whichever credential the protocol expects. The key never reaches
    /// a log or an error string.
    fn authored(&self, mut req: ureq::Request) -> ureq::Request {
        for (name, value) in self.headers() {
            req = req.set(&name, &value);
        }
        req
    }

    /// Exactly the headers auth contributes, lowercase-keyed. Separate from
    /// `authored` so a test can assert them without a socket.
    fn headers(&self) -> BTreeMap<String, String> {
        let mut h = BTreeMap::new();
        if self.cfg.protocol == Protocol::Anthropic {
            h.insert("anthropic-version".into(), "2023-06-01".into());
        }
        if is_opencode(&self.cfg.base_url) {
            opencode_headers(&mut h);
        }
        match (self.cfg.auth, &self.cfg.oauth) {
            // the Muse "token" is the cookie jar: it never goes into a header
            // of an HTTP call made through this client
            // (and `agy` keeps its own login: Zerith has no token to send)
            (AuthMode::Oauth, Some(cred))
                if matches!(cred.tool, OAuthTool::Muse | OAuthTool::Antigravity) => {}
            (AuthMode::Oauth, Some(cred)) => {
                h.insert(
                    "authorization".into(),
                    format!("Bearer {}", cred.access_token),
                );
                match cred.tool {
                    OAuthTool::ClaudeCode => {
                        h.insert("anthropic-beta".into(), "oauth-2025-04-20".into());
                    }
                    OAuthTool::Codex => {
                        h.insert("originator".into(), "codex_cli_rs".into());
                        if let Some(id) = &cred.account_id {
                            h.insert("chatgpt-account-id".into(), id.clone());
                        }
                    }
                    OAuthTool::Antigravity | OAuthTool::Muse => {}
                }
            }
            _ => {
                if let Some(key) = self
                    .cfg
                    .api_key
                    .as_deref()
                    .and_then(crate::config::normalize_api_key)
                {
                    match self.cfg.protocol {
                        Protocol::Anthropic => {
                            h.insert("x-api-key".into(), key);
                        }
                        // Responses takes the same Bearer the OpenAI path takes.
                        Protocol::OpenAi | Protocol::Responses => {
                            h.insert("authorization".into(), format!("Bearer {key}"));
                        }
                        // no API keys: Muse is a browser login, `agy` has its own
                        Protocol::Muse | Protocol::Gemini => {}
                    }
                }
            }
        }
        h
    }

    /// POSTs JSON with bounded retry. Only the send is retried: by the time
    /// this returns, no byte of the answer has been shown to anyone.
    // `ureq::Error` is large by its own design; boxing it here buys nothing.
    #[allow(clippy::result_large_err)]
    pub(crate) fn post(&self, path: &str, body: &Value, cancel: &Cancel) -> Result<ureq::Response> {
        let url = crate::bili::url(&self.cfg, self.endpoint(path));
        let payload = std::sync::Arc::new(serde_json::to_vec(body)?);
        retry::send(&self.retry, cancel, || {
            let req = self
                .routed(self.authored(self.agent.post(&url)))
                .set("Content-Type", "application/json");
            let payload = std::sync::Arc::clone(&payload);
            move || req.send_bytes(&payload)
        })
    }

    /// `post` or `post_stream`, adding one more `anthropic-beta` flag to the
    /// ones auth sets (comma-joined, as the API takes them).
    #[allow(clippy::result_large_err)]
    pub(crate) fn post_beta(
        &self,
        path: &str,
        body: &Value,
        stream: bool,
        beta: Option<&str>,
        cancel: &Cancel,
    ) -> Result<ureq::Response> {
        let Some(extra) = beta else {
            return if stream {
                self.post_stream(path, body, cancel)
            } else {
                self.post(path, body, cancel)
            };
        };
        let flags = match self.headers().get("anthropic-beta") {
            Some(own) => format!("{own},{extra}"),
            None => extra.to_string(),
        };
        let url = crate::bili::url(&self.cfg, self.endpoint(path));
        let payload = std::sync::Arc::new(serde_json::to_vec(body)?);
        retry::send(&self.retry, cancel, || {
            let req = self
                .routed(self.authored(self.agent.post(&url)))
                .set("Content-Type", "application/json")
                .set("anthropic-beta", &flags);
            let req = if stream {
                req.set("Accept", "text/event-stream")
            } else {
                req
            };
            let payload = std::sync::Arc::clone(&payload);
            move || req.send_bytes(&payload)
        })
    }

    /// The conversation id, when the request goes through billion-context.
    fn routed(&self, req: ureq::Request) -> ureq::Request {
        match crate::bili::session_header(&self.cfg) {
            Some(id) => req.set("x-acp-session", &id),
            None => req,
        }
    }

    /// Same as `post`, declaring an SSE answer. Streaming endpoints refuse a
    /// buffered `Accept`, so the header is not decoration here.
    #[allow(clippy::result_large_err)]
    pub(crate) fn post_stream(
        &self,
        path: &str,
        body: &Value,
        cancel: &Cancel,
    ) -> Result<ureq::Response> {
        let url = crate::bili::url(&self.cfg, self.endpoint(path));
        let payload = std::sync::Arc::new(serde_json::to_vec(body)?);
        retry::send(&self.retry, cancel, || {
            let req = self
                .routed(self.authored(self.agent.post(&url)))
                .set("Content-Type", "application/json")
                .set("Accept", "text/event-stream");
            let payload = std::sync::Arc::clone(&payload);
            move || req.send_bytes(&payload)
        })
    }

    /// Fails before the request when the provider needs a key it does not have.
    fn ensure_key(&self) -> Result<()> {
        let has_oauth = self.cfg.auth == AuthMode::Oauth && self.cfg.oauth.is_some();
        if self.cfg.kind.needs_key()
            && !has_oauth
            && self
                .cfg
                .api_key
                .as_deref()
                .and_then(crate::config::normalize_api_key)
                .is_none()
        {
            return Err(ProviderError::NoKey);
        }
        Ok(())
    }

    /// Endpoint + auth in one round trip. A 401 is a real answer and is reported
    /// as such; only a transport failure becomes an error.
    pub fn probe(&self) -> Probe {
        if self.cfg.protocol == Protocol::Gemini {
            let started = std::time::Instant::now();
            let found = crate::antigravity::models();
            let latency_ms = started.elapsed().as_millis() as u64;
            return match found {
                Ok(list) => Probe {
                    ok: !list.is_empty(),
                    status: 200,
                    latency_ms,
                    detail: format!("{} modelos pelo Antigravity CLI (agy)", list.len()),
                    model_names: list
                        .iter()
                        .map(|m| (m.id.clone(), m.name.clone()))
                        .collect(),
                    models: list.into_iter().map(|m| m.id).collect(),
                },
                Err(e) => Probe {
                    ok: false,
                    status: 0,
                    latency_ms,
                    models: Vec::new(),
                    model_names: std::collections::BTreeMap::new(),
                    detail: e,
                },
            };
        }
        if self.cfg.protocol == Protocol::Muse {
            // muse.ai has no /models: the login in the vault is the check
            let ok = self.cfg.oauth.is_some();
            return Probe {
                ok,
                status: if ok { 200 } else { 401 },
                latency_ms: 0,
                models: vec![crate::muse::MODEL_ID.to_string()],
                model_names: std::collections::BTreeMap::new(),
                detail: if ok {
                    "conta Muse no cofre (protocolo não oficial do muse.ai; sem ferramentas nativas: chamadas pelo prompt; uso estimado)".into()
                } else {
                    "sem login do Muse; entre em Contas".into()
                },
            };
        }
        let started = std::time::Instant::now();
        if self.cfg.kind == ProviderKind::OpenRouter {
            if self.ensure_key().is_err() {
                return Probe {
                    ok: false,
                    status: 401,
                    latency_ms: 0,
                    models: Vec::new(),
                    model_names: std::collections::BTreeMap::new(),
                    detail: "Chave de API do OpenRouter ausente.".into(),
                };
            }
            let key_url = self.endpoint("key");
            match self.request(&key_url).call() {
                Ok(r) if !(200..300).contains(&r.status()) => {
                    return Probe {
                        ok: false,
                        status: r.status(),
                        latency_ms: started.elapsed().as_millis() as u64,
                        models: Vec::new(),
                        model_names: std::collections::BTreeMap::new(),
                        detail: r.into_string().unwrap_or_default(),
                    };
                }
                Ok(_) => {}
                Err(ureq::Error::Status(status, r)) => {
                    return Probe {
                        ok: false,
                        status,
                        latency_ms: started.elapsed().as_millis() as u64,
                        models: Vec::new(),
                        model_names: std::collections::BTreeMap::new(),
                        detail: r.into_string().unwrap_or_else(|_| "no body".into()),
                    };
                }
                Err(e) => {
                    return Probe {
                        ok: false,
                        status: 0,
                        latency_ms: started.elapsed().as_millis() as u64,
                        models: Vec::new(),
                        model_names: std::collections::BTreeMap::new(),
                        detail: e.to_string(),
                    };
                }
            }
        }
        let url = self.endpoint("models");
        let resp = self.request(&url).call();
        let latency_ms = started.elapsed().as_millis() as u64;
        match resp {
            Ok(r) => {
                let status = r.status();
                let body = r.into_string().unwrap_or_default();
                let (models, model_names) = parse_models_with_names(&body);
                let detail = if models.is_empty() {
                    "endpoint answered but listed no models".to_string()
                } else {
                    format!("{} models", models.len())
                };
                Probe {
                    ok: (200..300).contains(&status),
                    status,
                    latency_ms,
                    models,
                    model_names,
                    detail,
                }
            }
            Err(ureq::Error::Status(status, r)) => Probe {
                ok: false,
                status,
                latency_ms,
                models: Vec::new(),
                model_names: std::collections::BTreeMap::new(),
                detail: r.into_string().unwrap_or_else(|_| "no body".into()),
            },
            Err(e) => Probe {
                ok: false,
                status: 0,
                latency_ms,
                models: Vec::new(),
                model_names: std::collections::BTreeMap::new(),
                detail: e.to_string(),
            },
        }
    }

    pub fn models(&self) -> Result<Vec<String>> {
        if self.cfg.protocol == Protocol::Gemini {
            return Ok(self.models_with_names()?.0);
        }
        if self.cfg.protocol == Protocol::Muse {
            return Ok(vec![crate::muse::MODEL_ID.to_string()]);
        }
        let url = self.endpoint("models");
        let body = self
            .request(&url)
            .call()
            .map_err(map_err)?
            .into_string()
            .map_err(|e| ProviderError::Transport(e.to_string()))?;
        let parsed: ModelsResponse = serde_json::from_str(&body)?;
        Ok(parsed.data.into_iter().map(|e| e.id).collect())
    }

    pub fn models_with_names(
        &self,
    ) -> Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
        if self.cfg.protocol == Protocol::Gemini {
            let list = crate::antigravity::models().map_err(ProviderError::Transport)?;
            return Ok((
                list.iter().map(|m| m.id.clone()).collect(),
                list.into_iter().map(|m| (m.id, m.name)).collect(),
            ));
        }
        if self.cfg.protocol == Protocol::Muse {
            return Ok((
                vec![crate::muse::MODEL_ID.to_string()],
                std::collections::BTreeMap::new(),
            ));
        }
        let url = self.endpoint("models");
        let body = self
            .request(&url)
            .call()
            .map_err(map_err)?
            .into_string()
            .map_err(|e| ProviderError::Transport(e.to_string()))?;
        Ok(parse_models_with_names(&body))
    }

    pub fn complete(&self, req: &ChatRequest, cancel: &Cancel) -> Result<Completion> {
        self.ensure_key()?;
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        if self.cfg.protocol == Protocol::Anthropic {
            return crate::anthropic::complete(self, req, cancel);
        }
        if self.cfg.protocol == Protocol::Responses {
            return crate::codex::complete(self, req, cancel);
        }
        if self.cfg.protocol == Protocol::Gemini {
            return crate::antigravity::complete(self, req, cancel);
        }
        if self.cfg.protocol == Protocol::Muse {
            return crate::muse::complete(self, req, cancel);
        }
        let resp = self.post("chat/completions", &body_for(self, req, false), cancel)?;
        let text = resp
            .into_string()
            .map_err(|e| ProviderError::Transport(e.to_string()))?;
        parse_completion(&text)
    }

    /// Asks a decisions model (OpenRouter's `/decisions`) to pick one of
    /// `criteria` (option -> meaning) for `state`. Returns each option's
    /// probability. These models answer no chat request at all.
    pub fn decide(
        &self,
        model: &str,
        instructions: &str,
        criteria: &[(&str, &str)],
        state: &str,
        cancel: &Cancel,
    ) -> Result<HashMap<String, f64>> {
        self.ensure_key()?;
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let criteria: BTreeMap<&str, &str> = criteria.iter().copied().collect();
        let body = json!({
            "model": model,
            "state": state,
            "questions": {"q": {
                "type": "choice",
                "instructions": instructions,
                "criteria": criteria,
            }},
        });
        let text = self
            .post("decisions", &body, cancel)?
            .into_string()
            .map_err(|e| ProviderError::Transport(e.to_string()))?;
        let v: Value =
            serde_json::from_str(&text).map_err(|e| ProviderError::Transport(e.to_string()))?;
        let answer = &v["answers"]["q"];
        if let Some(probs) = answer["probabilities"].as_object() {
            return Ok(probs
                .iter()
                .filter_map(|(k, p)| Some((k.clone(), p.as_f64()?)))
                .collect());
        }
        // `probabilities` is optional: the winner alone, with its confidence.
        match answer["choice"].as_str() {
            Some(c) => Ok(HashMap::from([(
                c.to_string(),
                answer["confidence"].as_f64().unwrap_or(1.0),
            )])),
            None => Err(ProviderError::Transport("decisão sem resposta".into())),
        }
    }

    /// Streams a completion, calling `on_event` per chunk. Cancellation is
    /// checked between chunks; the response is dropped, which closes the socket.
    ///
    /// Tool calls arrive as one `StreamEvent::ToolCalls` before the final
    /// `Done`, already assembled from their fragments.
    pub fn stream(
        &self,
        req: &ChatRequest,
        cancel: &Cancel,
        mut on_event: impl FnMut(StreamEvent),
    ) -> Result<()> {
        self.ensure_key()?;
        if self.cfg.protocol == Protocol::Anthropic {
            return crate::anthropic::stream(self, req, cancel, &mut on_event);
        }
        if self.cfg.protocol == Protocol::Responses {
            return crate::codex::stream(self, req, cancel, &mut on_event);
        }
        if self.cfg.protocol == Protocol::Gemini {
            return crate::antigravity::stream(self, req, cancel, &mut on_event);
        }
        if self.cfg.protocol == Protocol::Muse {
            return crate::muse::stream(self, req, cancel, &mut on_event);
        }
        let resp = self.post("chat/completions", &body_for(self, req, true), cancel)?;
        let mut state = OpenAiStream::default();
        crate::stream::for_each_data(resp, cancel, |data| state.feed(data, &mut on_event))?;
        state.finish(&mut on_event)
    }
}

pub(crate) fn is_openai_reasoning_model(model: &str) -> bool {
    let bare = model
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    ["o1", "o3", "o4", "gpt-5"].iter().any(|prefix| {
        bare == *prefix
            || bare
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(['-', '.', ':']))
    })
}

pub(crate) fn role_str(r: Role) -> &'static str {
    match r {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

/// The request body. Built as a `Value` because the optional fields differ by
/// message role, and a struct per role would be more code than the JSON.
pub(crate) fn body(req: &ChatRequest, stream: bool) -> Value {
    let image_turns =
        crate::images::active_image_message_indices(&req.messages, crate::images::MAX_IMAGE_TURNS);
    let messages: Vec<Value> = req
        .messages
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            let mut v = json!({"role": role_str(m.role), "content": m.content});
            let images = match m.role {
                Role::User if !m.synthetic && image_turns.contains(&idx) => {
                    crate::images::local_images(&m.content)
                }
                _ => Vec::new(),
            };
            if !images.is_empty() {
                let mut parts = vec![json!({"type": "text", "text": m.content})];
                parts.extend(
                    images
                        .iter()
                        .map(|i| json!({"type": "image_url", "image_url": {"url": i.data_url()}})),
                );
                v["content"] = json!(parts);
            }
            if !m.tool_calls.is_empty() {
                // `null` content beside tool calls: some servers reject "".
                if m.content.is_empty() {
                    v["content"] = Value::Null;
                }
                v["tool_calls"] = m
                    .tool_calls
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id,
                            "type": "function",
                            "function": {"name": c.name, "arguments": c.arguments}
                        })
                    })
                    .collect();
            }
            if let Some(id) = &m.tool_call_id {
                v["tool_call_id"] = json!(id);
            }
            v
        })
        .collect();
    let mut b = json!({"model": req.model, "messages": messages, "stream": stream});
    if let Some(n) = req.max_tokens {
        b["max_tokens"] = json!(n);
    }
    if let Some(t) = req
        .temperature
        .filter(|_| !is_openai_reasoning_model(&req.model))
    {
        b["temperature"] = json!(t);
    }
    // OpenAI-compatible servers take low/medium/high: `xhigh`/`max` go down to `high`.
    if let Some(e) =
        crate::clamp_effort(req.reasoning_effort.as_deref(), &["low", "medium", "high"])
    {
        b["reasoning_effort"] = json!(e);
    } else if req.model.to_ascii_lowercase().contains("deepseek") {
        // DeepSeek reasoning models (e.g. opencode-go:deepseek-v4.1-flash) default
        // to unbounded 10k+ token thinking loops when `reasoning_effort` is omitted
        // or set to `auto`. Bound it explicitly so simple turns stay fast.
        let raw = req
            .reasoning_effort
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase());
        let fallback = if matches!(raw.as_deref(), Some("off")) {
            "low"
        } else {
            "medium"
        };
        b["reasoning_effort"] = json!(fallback);
    }
    if stream {
        // OpenAI-compatible servers only report usage on a stream when asked;
        // without this the window shows no token counts at all.
        b["stream_options"] = json!({"include_usage": true});
    }
    if !req.tools.is_empty() {
        b["tools"] = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters
                    }
                })
            })
            .collect();
        if let Some(choice) = &req.tool_choice {
            b["tool_choice"] = match choice.as_str() {
                "auto" | "none" | "required" => json!(choice),
                name => json!({"type": "function", "function": {"name": name}}),
            };
        }
    }
    b
}

/// Default answer budget on OpenRouter (see [`body_for`]); the same 32k the
/// Anthropic requests carry.
const OPENROUTER_MAX_TOKENS: u32 = 32_000;

pub(crate) fn body_for(client: &Client, req: &ChatRequest, stream: bool) -> Value {
    let mut b = body(req, stream);
    // OpenAI's reasoning models reject `max_tokens` and other OpenAI models
    // reject `reasoning_effort`; compatible servers keep the classic names.
    if client.cfg.kind == ProviderKind::OpenAi {
        if let Some(obj) = b.as_object_mut() {
            if is_openai_reasoning_model(&req.model) {
                if let Some(n) = obj.remove("max_tokens") {
                    obj.insert("max_completion_tokens".into(), n);
                }
            } else {
                obj.remove("reasoning_effort");
            }
        }
    } else if let Some(start) = req
        .messages
        .iter()
        .rposition(|m| m.role == Role::User && !m.synthetic)
    {
        // DeepSeek / OpenAI-compatible reasoning models require `reasoning_content`
        // to be replayed on assistant messages within the active turn so multi-step
        // tool loops keep interleaved thinking instead of re-thinking from scratch.
        if let Some(arr) = b.get_mut("messages").and_then(Value::as_array_mut) {
            for (idx, (msg, val)) in req.messages.iter().zip(arr.iter_mut()).enumerate() {
                if idx > start && msg.role == Role::Assistant {
                    if let Some(r) = msg
                        .reasoning_content
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        val["reasoning_content"] = json!(r);
                    }
                }
            }
        }
    }
    // OpenRouter reserves credit for the whole `max_tokens` of every request
    // in flight; unset, it reserves the model's maximum (130k for DeepSeek),
    // so a few parallel subagents exhaust the budget (402
    // in_flight_budget_exhausted). An explicit cap (the low-credit retry) wins.
    // ponytail: one cap for every model; read the model's own output limit
    // from the OpenRouter catalog if a model needs more than 32k per answer.
    if client.cfg.kind == ProviderKind::OpenRouter && req.max_tokens.is_none() {
        b["max_tokens"] = json!(OPENROUTER_MAX_TOKENS);
    }
    if let Some(key) = req.prompt_cache_key.as_deref().filter(|k| !k.is_empty()) {
        if matches!(client.cfg.kind, ProviderKind::OpenAi | ProviderKind::Codex) {
            b["prompt_cache_key"] = json!(key);
        }
    }
    // OpenRouter preserves Anthropic prompt cache_control breakpoints when
    // targeting Claude models over the OpenAI-compatible wire.
    if client.cfg.kind == ProviderKind::OpenRouter
        && req.model.to_ascii_lowercase().contains("claude")
    {
        if let Some(msgs) = b.get_mut("messages").and_then(Value::as_array_mut) {
            if let Some(sys) = msgs.iter_mut().find(|m| m["role"] == "system") {
                if let Some(text) = sys
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    sys["content"] = json!([{
                        "type": "text",
                        "text": text,
                        "cache_control": {"type": "ephemeral"}
                    }]);
                }
            }
        }
    }
    b
}

pub(crate) fn parse_openai_usage(u: &Value) -> Option<Usage> {
    if !u.is_object() {
        return None;
    }
    let prompt_tokens = u["prompt_tokens"].as_u64().unwrap_or(0);
    let completion_tokens = u["completion_tokens"].as_u64().unwrap_or(0);
    let total_tokens = u["total_tokens"]
        .as_u64()
        .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));
    let cache_read_tokens = u["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .or_else(|| u["prompt_cache_hit_tokens"].as_u64())
        .or_else(|| u["cache_read_input_tokens"].as_u64())
        .unwrap_or(0);
    let cache_write_tokens = u["cache_creation_input_tokens"]
        .as_u64()
        .or_else(|| u["prompt_tokens_details"]["cache_write_tokens"].as_u64())
        .or_else(|| u["prompt_cache_creation_tokens"].as_u64())
        .unwrap_or(0);
    Some(Usage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
        cache_read_tokens,
        cache_write_tokens,
        estimated: false,
    })
}

fn parse_completion(text: &str) -> Result<Completion> {
    let v: Value = serde_json::from_str(text)?;
    if let Some(e) = v.get("error") {
        return Err(crate::stream::stream_error(e));
    }
    let choice = v
        .pointer("/choices/0")
        .ok_or_else(|| ProviderError::Malformed("resposta sem choices".into()))?;
    let msg = &choice["message"];
    let str_at = |v: &Value| v.as_str().map(str::to_string);
    let tool_calls = msg["tool_calls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .enumerate()
                .map(|(i, c)| ToolCall {
                    id: str_at(&c["id"]).unwrap_or_else(|| crate::stream::fallback_call_id(i)),
                    name: str_at(&c["function"]["name"]).unwrap_or_default(),
                    arguments: str_at(&c["function"]["arguments"]).unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Completion {
        text: str_at(&msg["content"]).unwrap_or_default(),
        // DeepSeek and most proxies say `reasoning_content`; OpenRouter and
        // opencode say `reasoning` (the stream reads both already).
        reasoning: str_at(&msg["reasoning_content"]).or_else(|| str_at(&msg["reasoning"])),
        usage: v.get("usage").and_then(parse_openai_usage),
        finish_reason: str_at(&choice["finish_reason"]),
        tool_calls,
        thinking_blocks: Vec::new(),
    })
}

pub(crate) fn error_message(e: &Value) -> String {
    e.get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatMessage, ToolDef};

    #[test]
    fn a_tool_round_trip_is_serialized_in_openai_shape() {
        let req = ChatRequest::new(
            "m",
            vec![
                ChatMessage::user("oi"),
                ChatMessage::assistant(
                    "",
                    vec![ToolCall {
                        id: "c1".into(),
                        name: "read_file".into(),
                        arguments: "{\"path\":\"a\"}".into(),
                    }],
                ),
                ChatMessage::tool("c1", "conteudo"),
            ],
        )
        .tools(vec![ToolDef {
            name: "read_file".into(),
            description: "d".into(),
            parameters: json!({"type": "object"}),
        }])
        .tool_choice("auto");
        let b = body(&req, true);
        assert_eq!(b["messages"][1]["content"], Value::Null);
        assert_eq!(
            b["messages"][1]["tool_calls"][0]["function"]["name"],
            "read_file"
        );
        assert_eq!(b["messages"][2]["role"], "tool");
        assert_eq!(b["messages"][2]["tool_call_id"], "c1");
        assert_eq!(b["tools"][0]["type"], "function");
        assert_eq!(b["tool_choice"], "auto");
    }

    #[test]
    fn a_blocking_answer_with_tool_calls_is_parsed() {
        let c = parse_completion(
            r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"x","type":"function","function":{"name":"glob","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
        )
        .unwrap();
        assert_eq!(c.text, "");
        assert_eq!(c.tool_calls[0].name, "glob");
        assert_eq!(c.finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn an_answer_without_choices_is_malformed_not_a_panic() {
        assert!(matches!(
            parse_completion("{}"),
            Err(ProviderError::Malformed(_))
        ));
    }

    #[test]
    fn oauth_mode_sends_bearer_and_the_anthropic_beta_header() {
        let mut cfg = ProviderConfig::new(crate::config::ProviderKind::Anthropic);
        cfg.base_url = "http://127.0.0.1:9".into();
        cfg.auth = AuthMode::Oauth;
        cfg.oauth = Some(crate::config::OAuthCredential {
            access_token: "tok-123".into(),
            refresh_token: Some("ref-456".into()),
            expires_at: 4_000_000_000,
            account_id: None,
            tool: OAuthTool::ClaudeCode,
            imported: Some(false),
        });
        let client = Client::new(cfg).unwrap();
        let h = client.headers();
        assert_eq!(
            h.get("authorization").map(String::as_str),
            Some("Bearer tok-123")
        );
        assert_eq!(
            h.get("anthropic-beta").map(String::as_str),
            Some("oauth-2025-04-20")
        );
        assert_eq!(h.get("x-api-key"), None);
        assert!(client.ensure_key().is_ok());
    }

    #[test]
    fn api_key_mode_keeps_x_api_key_and_no_beta_header() {
        let mut cfg = ProviderConfig::new(crate::config::ProviderKind::Anthropic);
        cfg.base_url = "http://127.0.0.1:9".into();
        cfg.api_key = Some("sk-ant-1".into());
        let h = Client::new(cfg).unwrap().headers();
        assert_eq!(h.get("x-api-key").map(String::as_str), Some("sk-ant-1"));
        assert_eq!(h.get("authorization"), None);
        assert_eq!(h.get("anthropic-beta"), None);
    }

    #[test]
    fn only_opencode_gets_the_session_header_and_it_is_the_turn_session() {
        let mut go = ProviderConfig::new(crate::config::ProviderKind::Custom).with_key("k");
        go.base_url = "https://opencode.ai/inference/go/openai/v1".into();
        let go = Client::new(go).unwrap();
        let h = {
            let _c = crate::bili::conversation("sess-42");
            go.headers()
        };
        assert_eq!(
            h.get("x-opencode-session").map(String::as_str),
            Some("sess-42")
        );
        assert!(h["user-agent"].starts_with("zerith/"));
        let outside = go.headers()["x-opencode-session"].clone();
        assert!(!outside.is_empty());
        assert_eq!(go.headers()["x-opencode-session"], outside, "stable");

        let _c = crate::bili::conversation("sess-42");
        for url in [
            "https://openrouter.ai/api/v1",
            "https://notopencode.ai/v1",
            "https://opencode.ai.evil.com/v1",
        ] {
            let mut cfg = ProviderConfig::new(crate::config::ProviderKind::Custom).with_key("k");
            cfg.base_url = url.into();
            let h = Client::new(cfg).unwrap().headers();
            assert_eq!(h.get("x-opencode-session"), None, "{url}");
            assert_eq!(h.get("user-agent"), None, "{url}");
        }
    }

    /// A `{:?}` of the config must never be enough to steal the session.
    #[test]
    fn debug_of_a_credential_hides_the_tokens() {
        let cred = crate::config::OAuthCredential {
            access_token: "secret-access".into(),
            refresh_token: Some("secret-refresh".into()),
            expires_at: 1,
            account_id: None,
            tool: OAuthTool::Codex,
            imported: Some(false),
        };
        let dbg = format!("{cred:?}");
        assert!(!dbg.contains("secret-access"));
        assert!(!dbg.contains("secret-refresh"));
    }

    #[test]
    fn prompt_cache_key_and_openrouter_claude_cache_control_are_emitted() {
        let openai = Client::new(ProviderConfig::new(ProviderKind::OpenAi)).unwrap();
        let req = ChatRequest::new(
            "gpt-4o",
            vec![ChatMessage::system("sys"), ChatMessage::user("hi")],
        )
        .prompt_cache_key("sess-42");
        let ob = body_for(&openai, &req, false);
        assert_eq!(ob["prompt_cache_key"], "sess-42");

        let or = Client::new(ProviderConfig::new(ProviderKind::OpenRouter)).unwrap();
        let creq = ChatRequest::new(
            "anthropic/claude-sonnet-4-5",
            vec![ChatMessage::system("sys"), ChatMessage::user("hi")],
        )
        .prompt_cache_key("sess-42");
        let orb = body_for(&or, &creq, false);
        assert!(orb.get("prompt_cache_key").is_none());
        // OpenRouter gets a bounded answer budget; an explicit one wins.
        assert_eq!(orb["max_tokens"], 32_000);
        assert_eq!(
            body_for(&or, &creq.clone().max_tokens(900), false)["max_tokens"],
            900
        );
        assert!(body_for(&openai, &req, false).get("max_tokens").is_none());
        assert_eq!(
            orb["messages"][0]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
    }

    #[test]
    fn openai_reasoning_models_get_max_completion_tokens_and_effort_only_there() {
        let openai = Client::new(ProviderConfig::new(ProviderKind::OpenAi)).unwrap();
        let mut req = ChatRequest::new("o3-mini", vec![ChatMessage::user("hi")]);
        req.max_tokens = Some(100);
        req.reasoning_effort = Some("high".into());
        let b = body_for(&openai, &req, false);
        assert_eq!(b["max_completion_tokens"], 100);
        assert!(b.get("max_tokens").is_none());
        assert_eq!(b["reasoning_effort"], "high");

        req.model = "gpt-4o".into();
        let b = body_for(&openai, &req, false);
        assert_eq!(b["max_tokens"], 100);
        assert!(b.get("reasoning_effort").is_none());

        // Other OpenAI-compatible servers keep the classic fields.
        let ds = Client::new(ProviderConfig::new(ProviderKind::DeepSeek)).unwrap();
        req.model = "o3-mini".into();
        let b = body_for(&ds, &req, false);
        assert_eq!(b["max_tokens"], 100);
        assert_eq!(b["reasoning_effort"], "high");
    }

    #[test]
    fn deepseek_models_cap_unbounded_reasoning_when_auto_or_unset() {
        let compat = Client::new(ProviderConfig::new(ProviderKind::DeepSeek)).unwrap();
        let mut req = ChatRequest::new("deepseek-v4.1-flash", vec![ChatMessage::user("hi")]);
        assert_eq!(body_for(&compat, &req, false)["reasoning_effort"], "medium");

        req.reasoning_effort = Some("auto".into());
        assert_eq!(body_for(&compat, &req, false)["reasoning_effort"], "medium");

        req.reasoning_effort = Some("off".into());
        assert_eq!(body_for(&compat, &req, false)["reasoning_effort"], "low");

        req.reasoning_effort = Some("low".into());
        assert_eq!(body_for(&compat, &req, false)["reasoning_effort"], "low");

        req.reasoning_effort = Some("high".into());
        assert_eq!(body_for(&compat, &req, false)["reasoning_effort"], "high");
    }

    #[test]
    fn interleaved_reasoning_content_is_replayed_only_in_current_turn_and_not_for_openai() {
        let msgs = vec![
            ChatMessage::user("first turn"),
            ChatMessage::assistant("old answer", vec![]).with_reasoning(Some("old thought".into())),
            ChatMessage::user("current turn"),
            ChatMessage::assistant(
                "",
                vec![ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
            )
            .with_reasoning(Some("step 1 thought".into())),
            ChatMessage::tool("c1", "file body"),
            ChatMessage::synthetic_user("[clock] now"),
            ChatMessage::assistant(
                "",
                vec![ToolCall {
                    id: "c2".into(),
                    name: "grep".into(),
                    arguments: "{}".into(),
                }],
            )
            .with_reasoning(Some("step 2 thought".into())),
            ChatMessage::tool("c2", "match"),
        ];
        let req = ChatRequest::new("deepseek-v4.1-flash", msgs);

        for kind in [ProviderKind::DeepSeek, ProviderKind::OpenRouter] {
            let client = Client::new(ProviderConfig::new(kind)).unwrap();
            let b = body_for(&client, &req, false);
            let arr = b["messages"].as_array().unwrap();
            assert!(
                arr[1].get("reasoning_content").is_none(),
                "previous turn reasoning must be omitted for {kind:?}"
            );
            assert_eq!(arr[3]["reasoning_content"], "step 1 thought");
            assert_eq!(arr[6]["reasoning_content"], "step 2 thought");
        }

        let openai = Client::new(ProviderConfig::new(ProviderKind::OpenAi)).unwrap();
        let b = body_for(&openai, &req, false);
        let arr = b["messages"].as_array().unwrap();
        assert!(arr[1].get("reasoning_content").is_none());
        assert!(arr[3].get("reasoning_content").is_none());
        assert!(arr[6].get("reasoning_content").is_none());
    }

    #[test]
    fn parse_openai_usage_reads_cached_tokens_across_providers() {
        let u1 = parse_openai_usage(&json!({
            "prompt_tokens": 1000,
            "completion_tokens": 50,
            "total_tokens": 1050,
            "prompt_tokens_details": {"cached_tokens": 768}
        }))
        .unwrap();
        assert_eq!(u1.cache_read_tokens, 768);

        let u2 = parse_openai_usage(&json!({
            "prompt_tokens": 900,
            "completion_tokens": 40,
            "prompt_cache_hit_tokens": 640
        }))
        .unwrap();
        assert_eq!(u2.cache_read_tokens, 640);
        assert_eq!(u2.total_tokens, 940);
    }

    #[test]
    fn reasoning_models_omit_temperature_while_gpt_4o_keeps_it() {
        for model in [
            "o1",
            "o1-mini",
            "o3",
            "openai/o3",
            "openrouter/openai/o3-mini",
            "o4-mini",
            "gpt-5",
            "gpt-5-codex",
            "openai/gpt-5-codex",
        ] {
            let req = ChatRequest::new(model, vec![ChatMessage::user("oi")]).temperature(0.7);
            let b = body(&req, false);
            assert!(
                b.get("temperature").is_none(),
                "expected temperature omitted for {model}: {b}"
            );
        }

        for model in ["gpt-4o", "openai/gpt-4o"] {
            let req = ChatRequest::new(model, vec![ChatMessage::user("oi")]).temperature(0.7);
            let b = body(&req, false);
            assert!(
                b.get("temperature").is_some(),
                "expected temperature retained for {model}: {b}"
            );
        }
    }

    #[test]
    fn headers_strip_whitespace_and_bearer_prefix_and_ensure_key_rejects_blank() {
        let mut cfg =
            ProviderConfig::new(ProviderKind::OpenRouter).with_key("  Bearer sk-or-clean \n");
        cfg.base_url = "http://127.0.0.1:9".into();
        let client = Client::new(cfg).unwrap();
        let h = client.headers();
        assert_eq!(
            h.get("authorization").map(String::as_str),
            Some("Bearer sk-or-clean")
        );
        assert!(client.ensure_key().is_ok());

        let mut ant = ProviderConfig::new(ProviderKind::Anthropic).with_key("Bearer sk-ant-clean ");
        ant.base_url = "http://127.0.0.1:9".into();
        let ant_h = Client::new(ant).unwrap().headers();
        assert_eq!(
            ant_h.get("x-api-key").map(String::as_str),
            Some("sk-ant-clean")
        );

        let blank =
            Client::new(ProviderConfig::new(ProviderKind::OpenRouter).with_key("   \t")).unwrap();
        assert!(matches!(blank.ensure_key(), Err(ProviderError::NoKey)));

        let bare_bearer =
            Client::new(ProviderConfig::new(ProviderKind::OpenRouter).with_key("Bearer  "))
                .unwrap();
        assert!(matches!(
            bare_bearer.ensure_key(),
            Err(ProviderError::NoKey)
        ));
    }

    #[test]
    fn openrouter_probe_validates_key_endpoint_even_when_models_is_public() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        fn spawn_mock(
            key_status: u16,
            key_body: &'static str,
            expected: usize,
        ) -> (String, std::thread::JoinHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = std::thread::spawn(move || {
                for _ in 0..expected {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    let (status_line, body) = if path.ends_with("/key") {
                        let line = if key_status == 200 {
                            "200 OK"
                        } else {
                            "401 Unauthorized"
                        };
                        (line, key_body)
                    } else {
                        ("200 OK", r#"{"data":[{"id":"anthropic/claude-sonnet-4"}]}"#)
                    };
                    let resp = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            });
            (format!("http://{addr}/api/v1"), handle)
        }

        // Missing key fails immediately without hitting the server.
        let mut missing_cfg = ProviderConfig::new(ProviderKind::OpenRouter);
        missing_cfg.base_url = "http://127.0.0.1:9/api/v1".into();
        let missing_probe = Client::new(missing_cfg).unwrap().probe();
        assert!(!missing_probe.ok);
        assert_eq!(missing_probe.status, 401);

        // Invalid key returns 401 from /key even though /models would return 200.
        let (bad_url, h1) = spawn_mock(
            401,
            r#"{"error":{"message":"User not found.","code":401}}"#,
            1,
        );
        let mut bad_cfg = ProviderConfig::new(ProviderKind::OpenRouter).with_key("sk-or-bad");
        bad_cfg.base_url = bad_url;
        let bad_probe = Client::new(bad_cfg).unwrap().probe();
        h1.join().unwrap();
        assert!(!bad_probe.ok);
        assert_eq!(bad_probe.status, 401);
        assert!(
            bad_probe.detail.contains("User not found."),
            "{}",
            bad_probe.detail
        );

        // Valid key passes /key and returns models from /models.
        let (ok_url, h2) = spawn_mock(200, r#"{"data":{"label":"ok"}}"#, 2);
        let mut ok_cfg = ProviderConfig::new(ProviderKind::OpenRouter).with_key("sk-or-good");
        ok_cfg.base_url = ok_url;
        let ok_probe = Client::new(ok_cfg).unwrap().probe();
        h2.join().unwrap();
        assert!(ok_probe.ok, "{}", ok_probe.detail);
        assert_eq!(ok_probe.status, 200);
        assert_eq!(
            ok_probe.models,
            vec!["anthropic/claude-sonnet-4".to_string()]
        );
    }

    #[test]
    fn parse_models_with_names_preserves_opencode_display_names() {
        let body = r#"{"data":[
            {"id":"deepseek-v4.1-flash","name":"DeepSeek V4.1 Flash 1214"},
            {"id":"deepseek-v4.1-flash-fast","display_name":"DeepSeek V4.1 Flash 1214 Fast"},
            {"id":"same-id","name":"same-id"},
            {"id":"bare-id"}
        ]}"#;
        let (ids, names) = parse_models_with_names(body);
        assert_eq!(
            ids,
            vec![
                "deepseek-v4.1-flash",
                "deepseek-v4.1-flash-fast",
                "same-id",
                "bare-id"
            ]
        );
        assert_eq!(
            names.get("deepseek-v4.1-flash").map(String::as_str),
            Some("DeepSeek V4.1 Flash 1214")
        );
        assert_eq!(
            names.get("deepseek-v4.1-flash-fast").map(String::as_str),
            Some("DeepSeek V4.1 Flash 1214 Fast")
        );
        assert!(!names.contains_key("same-id"));
        assert!(!names.contains_key("bare-id"));
    }
}
