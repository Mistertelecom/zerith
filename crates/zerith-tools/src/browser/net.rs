//! Network capture and replay for `browser`.
//!
//! `network` lists what the page asked its server for: method, URL, status,
//! which fields the body carried and the response type; `request=N` shows one
//! request whole, with the JSON shape of its answer. `replay` sends a
//! captured request again from inside the page, once per item of `items`,
//! with the item's fields swapped in. A web panel that adds one ONU per form
//! is driven once by hand, read, and repeated for fifty serial numbers in one
//! call, with the page's own cookies and CSRF header, instead of fifty rounds
//! of click and snapshot.
//!
//! Concept after OpenCLI's `browser network` (jackwener/OpenCLI, Apache-2.0),
//! rewritten on the CDP Network domain.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::{Cdp, SESSION};
use crate::{Exec, Result, ToolError};

/// Requests kept per browser session, newest last.
const KEEP: usize = 400;
/// Requests `network` lists before asking for a filter.
const LIST_MAX: usize = 40;
/// Characters of a response body `request=N` shows.
const BODY_SHOWN: usize = 3000;
/// Characters of each replayed answer shown.
const ANSWER_SHOWN: usize = 160;
/// Items one `replay` call accepts.
const MAX_ITEMS: usize = 200;
/// `replay` stops before an item when less than this is left of the call.
const RESERVE: Duration = Duration::from_secs(8);
/// One replayed request is abandoned after this long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// One request the page made, as CDP reported it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Entry {
    /// What `request=N` and `replay` refer to.
    pub n: u32,
    /// CDP `requestId`; a redirect reuses it for the next hop.
    pub id: String,
    pub method: String,
    pub url: String,
    /// CDP resource type: `Document`, `XHR`, `Fetch`, `Script`...
    pub kind: String,
    pub req_headers: Vec<(String, String)>,
    pub post: Option<String>,
    pub has_post: bool,
    pub status: Option<u16>,
    pub mime: String,
    pub done: bool,
    pub failed: Option<String>,
    pub size: u64,
}

/// The requests of one browser session.
#[derive(Debug, Default)]
pub(super) struct NetLog {
    entries: VecDeque<Entry>,
    next: u32,
}

impl NetLog {
    /// Feeds one `Network.*` event.
    pub(super) fn on_event(&mut self, method: &str, p: &Value) {
        let id = p["requestId"].as_str().unwrap_or_default();
        match method {
            "Network.requestWillBeSent" => {
                let req = &p["request"];
                let url = req["url"].as_str().unwrap_or_default();
                if url.starts_with("data:") || url.starts_with("blob:") {
                    return;
                }
                let redirect = &p["redirectResponse"];
                if !redirect.is_null() {
                    if let Some(e) = self.last_mut(id) {
                        e.status = status(&redirect["status"]);
                        e.mime = redirect["mimeType"].as_str().unwrap_or_default().into();
                        e.done = true;
                    }
                }
                self.next += 1;
                let post = req["postData"].as_str().map(String::from);
                self.entries.push_back(Entry {
                    n: self.next,
                    id: id.into(),
                    method: req["method"].as_str().unwrap_or("GET").into(),
                    url: url.into(),
                    kind: p["type"].as_str().unwrap_or("Other").into(),
                    req_headers: headers(&req["headers"]),
                    has_post: post.is_some() || req["hasPostData"].as_bool().unwrap_or(false),
                    post,
                    ..Entry::default()
                });
                while self.entries.len() > KEEP {
                    self.entries.pop_front();
                }
            }
            "Network.responseReceived" => {
                if let Some(e) = self.last_mut(id) {
                    let r = &p["response"];
                    e.status = status(&r["status"]);
                    e.mime = r["mimeType"].as_str().unwrap_or_default().into();
                    if let Some(t) = p["type"].as_str() {
                        e.kind = t.into();
                    }
                }
            }
            "Network.loadingFinished" => {
                if let Some(e) = self.last_mut(id) {
                    e.done = true;
                    e.size = p["encodedDataLength"].as_f64().unwrap_or(0.0) as u64;
                }
            }
            "Network.loadingFailed" => {
                if let Some(e) = self.last_mut(id) {
                    e.done = true;
                    e.failed = Some(if p["canceled"] == true {
                        "cancelada".into()
                    } else {
                        p["errorText"].as_str().unwrap_or("falhou").into()
                    });
                }
            }
            _ => {}
        }
    }

    fn last_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().rev().find(|e| e.id == id)
    }

    pub(super) fn get(&self, n: u32) -> Option<&Entry> {
        self.entries.iter().find(|e| e.n == n)
    }

    fn set_post(&mut self, n: u32, post: String) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.n == n) {
            e.post = Some(post);
        }
    }

    /// The list `network` prints: newest last, static files hidden unless
    /// `all`, at most [`LIST_MAX`] lines.
    pub(super) fn list(&self, filter: Option<&str>, all: bool) -> String {
        if self.entries.is_empty() {
            return "Nenhuma requisição capturada nesta sessão. A captura começa quando o navegador está aberto: \
                    faça a ação na página (salvar, buscar, adicionar) e chame network de novo."
                .into();
        }
        let needle = filter.map(str::to_lowercase);
        let mut hidden = 0usize;
        let shown: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| {
                needle.as_deref().is_none_or(|f| {
                    e.url.to_lowercase().contains(f)
                        || e.method.eq_ignore_ascii_case(f)
                        || e.kind.eq_ignore_ascii_case(f)
                })
            })
            .filter(|e| {
                let keep = all || !is_asset(e);
                hidden += usize::from(!keep);
                keep
            })
            .collect();
        if shown.is_empty() {
            return format!(
                "Nenhuma requisição corresponde{}; {} arquivo(s) estático(s) oculto(s) (all=true mostra).",
                filter.map(|f| format!(" a `{f}`")).unwrap_or_default(),
                hidden
            );
        }
        let skip = shown.len().saturating_sub(LIST_MAX);
        let mut out = format!(
            "{} requisição(ões){}{}:\n",
            shown.len(),
            if skip > 0 {
                format!(", mostrando as {LIST_MAX} últimas (use filter)")
            } else {
                String::new()
            },
            if hidden > 0 {
                format!("; {hidden} arquivo(s) estático(s) oculto(s), all=true mostra")
            } else {
                String::new()
            }
        );
        for e in &shown[skip..] {
            out.push_str(&line(e));
            out.push('\n');
        }
        out.push_str(
            "Use request=N para ver uma requisição inteira e replay request=N items=[...] para repeti-la com outros valores.",
        );
        out
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

fn status(v: &Value) -> Option<u16> {
    v.as_u64().and_then(|s| u16::try_from(s).ok())
}

fn headers(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Pictures, styles, scripts and fonts: what a page loads, not what it asks.
fn is_asset(e: &Entry) -> bool {
    matches!(
        e.kind.as_str(),
        "Image"
            | "Font"
            | "Stylesheet"
            | "Script"
            | "Media"
            | "Manifest"
            | "TextTrack"
            | "Prefetch"
            | "Ping"
            | "Preflight"
            | "CSPViolationReport"
    ) || e
        .url
        .split(['?', '#'])
        .next()
        .is_some_and(|u| u.ends_with(".ico"))
}

fn line(e: &Entry) -> String {
    let status = match (&e.failed, e.status) {
        (Some(f), _) => format!("falhou ({f})"),
        (None, Some(s)) => s.to_string(),
        (None, None) if e.done => "?".into(),
        (None, None) => "…".into(),
    };
    let body = if e.has_post {
        let ct = header(&e.req_headers, "content-type");
        format!("  corpo: {}", summary(&parse_body(e.post.as_deref(), ct)))
    } else {
        String::new()
    };
    let answer = if e.mime.is_empty() {
        String::new()
    } else if e.size > 0 {
        format!(" → {} {}", e.mime, bytes(e.size))
    } else {
        format!(" → {}", e.mime)
    };
    format!(
        "#{} {} {} {} {}{body}{answer}",
        e.n,
        e.method,
        status,
        e.kind,
        cut(&e.url, 140)
    )
}

fn bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}…")
    }
}

// --- request bodies -------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Body {
    None,
    Json(Value),
    Form(Vec<(String, String)>),
    Multipart,
    Text(String),
}

fn parse_body(post: Option<&str>, content_type: Option<&str>) -> Body {
    let Some(post) = post else {
        return Body::None;
    };
    let ct = content_type.unwrap_or_default().to_ascii_lowercase();
    if ct.contains("multipart/") {
        return Body::Multipart;
    }
    let t = post.trim_start();
    if ct.contains("json") || t.starts_with('{') || t.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(post) {
            return Body::Json(v);
        }
    }
    let looks_form = !post.is_empty()
        && !post.contains(char::is_whitespace)
        && post.split('&').all(|p| p.contains('=') || p.is_empty());
    if ct.contains("x-www-form-urlencoded") || (ct.is_empty() && looks_form) {
        return Body::Form(decode_pairs(post));
    }
    Body::Text(post.to_string())
}

fn summary(b: &Body) -> String {
    fn names<'a>(it: impl Iterator<Item = &'a str>, n: usize) -> String {
        let all: Vec<&str> = it.collect();
        let mut s = all.iter().take(8).copied().collect::<Vec<_>>().join(", ");
        if n > 8 {
            s.push_str(", …");
        }
        s
    }
    match b {
        Body::None => "(não capturado)".into(),
        Body::Json(Value::Object(m)) => {
            format!("json {{{}}}", names(m.keys().map(String::as_str), m.len()))
        }
        Body::Json(Value::Array(a)) => format!("json [{} itens]", a.len()),
        Body::Json(v) => format!("json {v}"),
        Body::Form(p) => format!(
            "form ({})",
            names(p.iter().map(|(k, _)| k.as_str()), p.len())
        ),
        Body::Multipart => "multipart".into(),
        Body::Text(t) => format!("texto {} chars", t.chars().count()),
    }
}

/// Field names whose value is a credential: shown masked, still replayed.
fn secretish(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    [
        "pass",
        "pwd",
        "senha",
        "secret",
        "apikey",
        "api_key",
        "access_token",
        "auth",
    ]
    .iter()
    .any(|s| k.contains(s))
}

fn hidden_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "cookie" | "set-cookie" | "authorization" | "proxy-authorization"
    )
}

fn masked_json(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let v = if secretish(k) && !v.is_object() && !v.is_array() {
                        json!("[segredo]")
                    } else {
                        masked_json(v)
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(masked_json).collect()),
        other => other.clone(),
    }
}

/// The JSON's structure without its data: `{ok: bool, data: [{id: number} ×12]}`.
fn shape(v: &Value, depth: usize) -> String {
    match v {
        Value::Object(m) if depth == 0 => {
            if m.is_empty() {
                "{}".into()
            } else {
                "{…}".into()
            }
        }
        Value::Object(m) => {
            let mut parts: Vec<String> = m
                .iter()
                .take(12)
                .map(|(k, v)| format!("{k}: {}", shape(v, depth - 1)))
                .collect();
            if m.len() > 12 {
                parts.push("…".into());
            }
            format!("{{{}}}", parts.join(", "))
        }
        Value::Array(a) if a.is_empty() => "[]".into(),
        Value::Array(a) => format!("[{} ×{}]", shape(&a[0], depth.saturating_sub(1)), a.len()),
        Value::String(_) => "string".into(),
        Value::Number(_) => "number".into(),
        Value::Bool(_) => "bool".into(),
        Value::Null => "null".into(),
    }
}

/// `request=N`: the request whole (credentials masked) and the start of its
/// answer.
fn describe(e: &Entry, answer: std::result::Result<&str, &str>) -> String {
    let mut out = format!("#{} {} {}\n", e.n, e.method, e.url);
    out.push_str(&format!(
        "Tipo: {} · Status: {} · Resposta: {}{}\n",
        e.kind,
        e.failed
            .clone()
            .or_else(|| e.status.map(|s| s.to_string()))
            .unwrap_or_else(|| "sem resposta ainda".into()),
        if e.mime.is_empty() { "?" } else { &e.mime },
        if e.size > 0 {
            format!(", {}", bytes(e.size))
        } else {
            String::new()
        }
    ));
    let (_, query) = split_query(&e.url);
    if let Some(q) = query {
        out.push_str("Parâmetros da URL:\n");
        for (k, v) in decode_pairs(q) {
            out.push_str(&format!("  {k} = {}\n", shown_value(&k, &v)));
        }
    }
    // Only what replay sends again, and the Referer it keeps: User-Agent and
    // sec-ch-ua are the browser's own and only add noise.
    out.push_str("Cabeçalhos da requisição:\n");
    let mut skipped = 0;
    for (k, v) in &e.req_headers {
        let v = if hidden_header(k) {
            "[oculto]".to_string()
        } else if forbidden(k) && !k.eq_ignore_ascii_case("referer") {
            skipped += 1;
            continue;
        } else {
            cut(v, 200)
        };
        out.push_str(&format!("  {k}: {v}\n"));
    }
    if skipped > 0 {
        out.push_str(&format!("  (+{skipped} do próprio navegador, omitidos)\n"));
    }
    let ct = header(&e.req_headers, "content-type");
    match parse_body(e.post.as_deref(), ct) {
        Body::None if e.has_post => out.push_str("Corpo: (o navegador não guardou)\n"),
        Body::None => {}
        Body::Json(v) => {
            let pretty = serde_json::to_string_pretty(&masked_json(&v)).unwrap_or_default();
            out.push_str(&format!("Corpo (json):\n{}\n", cut(&pretty, BODY_SHOWN)));
        }
        Body::Form(pairs) => {
            out.push_str("Corpo (form):\n");
            for (k, v) in pairs {
                out.push_str(&format!("  {k} = {}\n", shown_value(&k, &v)));
            }
        }
        Body::Multipart => out.push_str("Corpo: multipart (replay não troca campos dele)\n"),
        Body::Text(t) => out.push_str(&format!("Corpo (texto):\n{}\n", cut(&t, BODY_SHOWN))),
    }
    match answer {
        Ok(text) => {
            if let Ok(v) = serde_json::from_str::<Value>(text) {
                out.push_str(&format!("Resposta (formato): {}\n", shape(&v, 3)));
            }
            out.push_str(&format!(
                "Resposta (início):\n{}\n",
                if text.is_empty() {
                    "(vazia)".to_string()
                } else {
                    cut(text, BODY_SHOWN)
                }
            ));
        }
        Err(why) => out.push_str(&format!("Resposta: {why}\n")),
    }
    let fields = replayable_fields(e);
    if !fields.is_empty() {
        let example = fields.iter().find(|f| !secretish(f)).unwrap_or(&fields[0]);
        out.push_str(&format!(
            "Campos que replay troca: {}. Ex.: replay request={} items=[{{\"{example}\": \"...\"}}]",
            fields.join(", "),
            e.n,
        ));
    }
    out.trim_end().to_string()
}

fn shown_value(key: &str, v: &str) -> String {
    if secretish(key) {
        "[segredo]".into()
    } else {
        cut(v, 200)
    }
}

/// Every field name `replay` can swap: body fields (JSON paths of scalars,
/// form names) and URL parameters.
fn replayable_fields(e: &Entry) -> Vec<String> {
    let mut out = Vec::new();
    match parse_body(e.post.as_deref(), header(&e.req_headers, "content-type")) {
        Body::Json(v) => json_paths(&v, "", &mut out),
        Body::Form(p) => out.extend(p.into_iter().map(|(k, _)| k)),
        _ => {}
    }
    if let (_, Some(q)) = split_query(&e.url) {
        out.extend(decode_pairs(q).into_iter().map(|(k, _)| k));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|k| seen.insert(k.clone()));
    out
}

fn json_paths(v: &Value, prefix: &str, out: &mut Vec<String>) {
    if out.len() >= 40 {
        return;
    }
    if let Value::Object(m) = v {
        for (k, v) in m {
            let p = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            if v.is_object() {
                json_paths(v, &p, out);
            } else {
                out.push(p);
            }
        }
    }
}

// --- form encoding (application/x-www-form-urlencoded) --------------------------

fn split_query(url: &str) -> (&str, Option<&str>) {
    let no_frag = url.split('#').next().unwrap_or(url);
    match no_frag.split_once('?') {
        Some((base, q)) => (base, Some(q)),
        None => (no_frag, None),
    }
}

fn decode_pairs(s: &str) -> Vec<(String, String)> {
    s.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

fn decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        (b as char).to_digit(16).map(|d| d as u8)
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                out.push(c as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{c:02X}")),
        }
    }
    out
}

fn encode_pairs(p: &[(String, String)]) -> String {
    p.iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Sets the scalar at a dotted path that already exists (`a.b`, `list.0.c`).
fn json_set(root: &mut Value, path: &str, value: &Value) -> bool {
    let mut cur = root;
    let parts: Vec<&str> = path.split('.').collect();
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        let next = match cur {
            Value::Object(m) => m.get_mut(*part),
            Value::Array(a) => part.parse::<usize>().ok().and_then(|n| a.get_mut(n)),
            _ => None,
        };
        let Some(next) = next else {
            return false;
        };
        if last {
            *next = value.clone();
            return true;
        }
        cur = next;
    }
    false
}

/// One item applied to the captured request: the URL and body to send.
/// Every key must name a field the request already has, so a typo fails
/// before anything is sent.
fn apply(
    e: &Entry,
    item: &Map<String, Value>,
) -> std::result::Result<(String, Option<String>), String> {
    let body = parse_body(e.post.as_deref(), header(&e.req_headers, "content-type"));
    let (base, query) = split_query(&e.url);
    let mut q = query.map(decode_pairs).unwrap_or_default();
    let (mut json_body, mut form_body) = match &body {
        Body::Json(v) => (Some(v.clone()), None),
        Body::Form(p) => (None, Some(p.clone())),
        _ => (None, None),
    };
    let (mut q_changed, mut body_changed) = (false, false);
    for (k, v) in item {
        let mut found = false;
        if let Some(j) = json_body.as_mut() {
            if json_set(j, k, v) {
                found = true;
                body_changed = true;
            }
        }
        if let Some(f) = form_body.as_mut() {
            for (_, fv) in f.iter_mut().filter(|(fk, _)| fk == k) {
                *fv = as_text(v);
                found = true;
                body_changed = true;
            }
        }
        for (_, qv) in q.iter_mut().filter(|(qk, _)| qk == k) {
            *qv = as_text(v);
            found = true;
            q_changed = true;
        }
        if !found {
            let fields = replayable_fields(e);
            return Err(format!(
                "o campo `{k}` não existe na requisição #{}; campos: {}",
                e.n,
                if fields.is_empty() {
                    "nenhum (corpo multipart, texto livre ou vazio)".to_string()
                } else {
                    fields.join(", ")
                }
            ));
        }
    }
    let url = if q_changed {
        let frag = e
            .url
            .split_once('#')
            .map(|(_, f)| format!("#{f}"))
            .unwrap_or_default();
        format!("{base}?{}{frag}", encode_pairs(&q))
    } else {
        e.url.clone()
    };
    let body = if !body_changed {
        e.post.clone()
    } else if let Some(j) = json_body {
        Some(j.to_string())
    } else {
        form_body.map(|f| encode_pairs(&f))
    };
    Ok((url, body))
}

/// Headers the page may not set itself in `fetch`, or that the browser fills.
fn forbidden(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with(':')
        || n.starts_with("sec-")
        || n.starts_with("proxy-")
        || matches!(
            n.as_str(),
            "cookie"
                | "host"
                | "content-length"
                | "connection"
                | "origin"
                | "referer"
                | "user-agent"
                | "accept-encoding"
                | "accept-charset"
                | "keep-alive"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "date"
                | "expect"
                | "dnt"
                | "via"
        )
}

/// `scheme://host[:port]` of a URL, lowercased, as `location.origin` gives it.
fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?.to_ascii_lowercase();
    let scheme = scheme.to_ascii_lowercase();
    let host = match (scheme.as_str(), host.rsplit_once(':')) {
        ("http", Some((h, "80"))) | ("https", Some((h, "443"))) => h.to_string(),
        _ => host,
    };
    Some(format!("{scheme}://{host}"))
}

// --- the actions ------------------------------------------------------------------

/// Turns capture on for a new session. Engines without the Network domain
/// (some Kitesurf builds) just capture nothing.
pub(super) fn enable(c: &mut Cdp, exec: &Exec<'_>) {
    let _ = c.call(
        "Network.enable",
        json!({
            "maxPostDataSize": 65_536,
            "maxResourceBufferSize": 2 << 20,
            "maxTotalBufferSize": 16 << 20,
        }),
        exec,
    );
}

/// Method and URL of captured request `n`, if the session is free to look.
fn captured(n: u32) -> Option<(String, String)> {
    let g = SESSION.try_lock().ok()?;
    let e = g.as_ref()?.net.get(n)?;
    Some((e.method.clone(), e.url.clone()))
}

/// Whether a `replay` call may change data: anything but GET/HEAD, and a
/// request this side cannot see counts as a change.
pub(super) fn replay_writes(args: &Value) -> bool {
    let Ok(n) = request_n(args) else {
        return true;
    };
    !captured(n).is_some_and(|(m, _)| matches!(m.as_str(), "GET" | "HEAD"))
}

fn request_n(args: &Value) -> Result<u32> {
    args["request"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| {
            ToolError::BadArguments("replay precisa de request=N (o número em network)".into())
        })
}

/// Reads events already waiting (late answers) without blocking long.
fn pump(c: &mut Cdp, dur: Duration, exec: &Exec<'_>) -> Result<()> {
    c.wait(&[], dur, exec).map(|_| ())
}

/// The captured request `n`, its body fetched from the browser when the
/// event did not carry it.
fn entry(c: &mut Cdp, n: u32, exec: &Exec<'_>) -> Result<Entry> {
    let e = c.net.get(n).cloned().ok_or_else(|| {
        ToolError::BadArguments(format!(
            "não há requisição #{n} capturada nesta sessão; chame network para ver os números"
        ))
    })?;
    if e.has_post && e.post.is_none() {
        if let Ok(r) = c.call(
            "Network.getRequestPostData",
            json!({"requestId": e.id}),
            exec,
        ) {
            if let Some(p) = r["postData"].as_str() {
                c.net.set_post(n, p.to_string());
                return Ok(c.net.get(n).cloned().unwrap_or(e));
            }
        }
    }
    Ok(e)
}

/// `network`: the list, one request whole (`request=N`) or a cleared log.
pub(super) fn network(c: &mut Cdp, args: &Value, exec: &Exec<'_>) -> Result<String> {
    if args["clear"].as_bool() == Some(true) {
        pump(c, Duration::ZERO, exec)?;
        c.net.clear();
        return Ok("Captura de rede limpa. Faça a ação na página (salvar, adicionar) e chame network para ver o que ela enviou.".into());
    }
    // Answers to the last click may still be arriving.
    pump(c, Duration::from_millis(400), exec)?;
    let Some(n) = args["request"].as_u64() else {
        return Ok(c.net.list(
            super::opt_str(args, "filter"),
            args["all"].as_bool().unwrap_or(false),
        ));
    };
    let n = u32::try_from(n).map_err(|_| ToolError::BadArguments("request inválido".into()))?;
    let e = entry(c, n, exec)?;
    let answer = if e.failed.is_some() {
        Err("a requisição falhou, sem corpo".to_string())
    } else if (300..400).contains(&e.status.unwrap_or(0)) {
        Err("redirecionamento, sem corpo".to_string())
    } else {
        match c.call("Network.getResponseBody", json!({"requestId": e.id}), exec) {
            Ok(r) if r["base64Encoded"] == true => Err(format!(
                "binária ({}), não mostrada",
                if e.mime.is_empty() { "?" } else { &e.mime }
            )),
            Ok(r) => Ok(r["body"].as_str().unwrap_or_default().to_string()),
            Err(_) => {
                Err("indisponível (a página navegou ou o navegador descartou o corpo)".to_string())
            }
        }
    };
    Ok(describe(&e, answer.as_deref().map_err(String::as_str)))
}

/// `replay`: sends request `N` again from inside the page, once per item.
pub(super) fn replay(c: &mut Cdp, args: &Value, exec: &Exec<'_>) -> Result<String> {
    let n = request_n(args)?;
    pump(c, Duration::ZERO, exec)?;
    let e = entry(c, n, exec)?;
    if e.has_post && e.post.is_none() {
        return Err(ToolError::Failed(format!(
            "o navegador não guardou o corpo da requisição #{n}; faça a ação na página de novo e use o número novo"
        )));
    }
    // fetch() from the page carries its cookies only to its own origin; a
    // request elsewhere would go out without the session and fail CORS.
    let here = c.eval("location.origin", exec)?["value"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let there = origin(&e.url).unwrap_or_default();
    if here != there {
        return Err(ToolError::Failed(format!(
            "a página aberta está em {here}, a requisição #{n} vai para {there}: abra o painel (navigate {there}/) e repita o replay, para ele sair com a sessão do painel"
        )));
    }
    let items: Vec<Map<String, Value>> = match &args["items"] {
        Value::Null => vec![Map::new()],
        Value::Array(a) if !a.is_empty() && a.len() <= MAX_ITEMS => a
            .iter()
            .enumerate()
            .map(|(i, v)| {
                v.as_object().cloned().ok_or_else(|| {
                    ToolError::BadArguments(format!(
                        "items[{i}] precisa ser um objeto {{campo: valor}}"
                    ))
                })
            })
            .collect::<Result<_>>()?,
        _ => {
            return Err(ToolError::BadArguments(format!(
                "items precisa ser uma lista de 1 a {MAX_ITEMS} objetos {{campo: valor}}"
            )))
        }
    };
    // Every item is checked before the first request leaves.
    let plans = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            apply(&e, item).map_err(|m| ToolError::BadArguments(format!("item {}: {m}", i + 1)))
        })
        .collect::<Result<Vec<_>>>()?;
    let delay = Duration::from_millis(args["delay_ms"].as_u64().unwrap_or(250).min(10_000));
    let stop_on_error = args["stop_on_error"].as_bool().unwrap_or(true);
    let headers: Map<String, Value> = e
        .req_headers
        .iter()
        .filter(|(k, _)| !forbidden(k))
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let no_body = matches!(e.method.as_str(), "GET" | "HEAD");
    // Some routers refuse a form whose Referer is not their own page.
    let referrer = header(&e.req_headers, "referer")
        .filter(|r| origin(r).as_deref() == Some(there.as_str()))
        .map_or(Value::Null, |r| json!(r));

    let total = plans.len();
    let mut lines = Vec::with_capacity(total);
    let (mut ok, mut failed) = (0usize, 0usize);
    let mut stopped: Option<String> = None;
    for (i, (url, body)) in plans.iter().enumerate() {
        exec.check()?;
        let left = exec.deadline.saturating_duration_since(Instant::now());
        if left < RESERVE {
            stopped = Some(format!(
                "o tempo desta chamada acabou: os itens {}–{total} não foram enviados; chame replay de novo só com eles",
                i + 1
            ));
            break;
        }
        let timeout = REQUEST_TIMEOUT.min(left.saturating_sub(Duration::from_secs(5)));
        // An HTML answer is read as its text: "ONU cadastrada", or the
        // alert() of an error page, instead of 160 characters of <head>.
        let js = format!(
            "(async () => {{ const ctl = new AbortController(); const t = setTimeout(() => ctl.abort(), {ms}); \
             try {{ const opts = {{method: {method}, headers: {headers}, credentials: 'include', redirect: 'follow', signal: ctl.signal}}; \
             const body = {body}; if (body !== null) opts.body = body; const ref = {referrer}; if (ref) opts.referrer = ref; \
             const r = await fetch({url}, opts); const ct = r.headers.get('content-type') || ''; let text = await r.text(); \
             if (/html/i.test(ct)) {{ try {{ const d = new DOMParser().parseFromString(text, 'text/html'); \
             text = (d.body && d.body.textContent.trim()) || d.documentElement.textContent || ''; }} catch (_) {{}} }} \
             return {{status: r.status, ok: r.ok, type: ct.split(';')[0].trim(), body: text.slice(0, 2000)}}; \
             }} catch (e) {{ return {{error: String((e && e.message) || e)}}; }} finally {{ clearTimeout(t); }} }})()",
            ms = timeout.as_millis(),
            url = json!(url),
            method = json!(e.method),
            headers = Value::Object(headers.clone()),
            body = if no_body { Value::Null } else { json!(body) },
        );
        let r = c.eval(&js, exec)?["value"].take();
        let (good, text) = match r["error"].as_str() {
            Some(err) => (false, format!("erro: {err}")),
            None => {
                let status = r["status"].as_u64().unwrap_or(0);
                let answer = r["body"]
                    .as_str()
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let kind = r["type"].as_str().filter(|t| !t.is_empty());
                (
                    r["ok"] == true,
                    format!(
                        "{status}{} {}",
                        kind.map(|k| format!(" {k}")).unwrap_or_default(),
                        if answer.is_empty() {
                            "(sem corpo)".to_string()
                        } else {
                            cut(&answer, ANSWER_SHOWN)
                        }
                    ),
                )
            }
        };
        lines.push(format!("  {}. {}", i + 1, text.trim_end()));
        if good {
            ok += 1;
        } else {
            failed += 1;
            if stop_on_error && i + 1 < total {
                stopped = Some(format!(
                    "parou no item {} (stop_on_error=true): os itens {}–{total} não foram enviados; \
                     confira o erro e mande só os que faltam",
                    i + 1,
                    i + 2
                ));
                break;
            }
        }
        if i + 1 < total && !delay.is_zero() {
            let until = Instant::now() + delay;
            while Instant::now() < until {
                exec.check()?;
                std::thread::sleep(Duration::from_millis(50).min(until - Instant::now()));
            }
        }
    }
    let sent = ok + failed;
    let mut out = format!(
        "replay #{n} {} {} — {sent} de {total} enviados: {ok} ok{}\n{}",
        e.method,
        cut(&e.url, 120),
        if failed > 0 {
            format!(", {failed} com erro")
        } else {
            String::new()
        },
        lines.join("\n")
    );
    if let Some(s) = stopped {
        out.push_str(&format!("\n{s}"));
    }
    out.push_str("\nUm 200 nem sempre é sucesso: painéis de equipamento costumam devolver o erro no corpo; leia as respostas acima.");
    Ok(out)
}

/// What the approval card shows for `network` and `replay`: the method and
/// URL that will be sent again and how many times.
pub(super) fn label(action: &str, args: &Value) -> Result<String> {
    if action == "network" {
        return Ok(
            match (args["request"].as_u64(), super::opt_str(args, "filter")) {
                (Some(n), _) => format!("#{n}"),
                (None, Some(f)) => format!("filtro {f}"),
                _ if args["clear"].as_bool() == Some(true) => "limpar".into(),
                _ => String::new(),
            },
        );
    }
    let n = request_n(args)?;
    let count = args["items"].as_array().map_or(1, Vec::len);
    let times = if count == 1 { "vez" } else { "vezes" };
    Ok(match captured(n) {
        Some((method, url)) => format!("#{n} {method} {} × {count} {times}", cut(&url, 120)),
        None => format!("#{n} × {count} {times}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(
        log: &mut NetLog,
        id: &str,
        method: &str,
        url: &str,
        kind: &str,
        headers: Value,
        post: Option<&str>,
    ) {
        let mut req = json!({"url": url, "method": method, "headers": headers});
        if let Some(p) = post {
            req["postData"] = json!(p);
            req["hasPostData"] = json!(true);
        }
        log.on_event(
            "Network.requestWillBeSent",
            &json!({"requestId": id, "request": req, "type": kind}),
        );
    }

    fn answered(log: &mut NetLog, id: &str, status: u16, mime: &str, size: u64) {
        log.on_event(
            "Network.responseReceived",
            &json!({"requestId": id, "response": {"status": status, "mimeType": mime, "headers": {}}}),
        );
        log.on_event(
            "Network.loadingFinished",
            &json!({"requestId": id, "encodedDataLength": size}),
        );
    }

    fn onu_post() -> Entry {
        let mut log = NetLog::default();
        sent(
            &mut log,
            "7",
            "POST",
            "http://10.0.0.1/api/onu?olt=1&slot=3",
            "XHR",
            json!({"Content-Type": "application/json", "X-CSRF-Token": "tok123", "Cookie": "sid=abc",
                   "User-Agent": "Mozilla/5.0", "sec-ch-ua": "\"Chromium\""}),
            Some(r#"{"sn":"HWTC0001","profile":10,"vlan":{"id":100},"password":"s3cr3t"}"#),
        );
        answered(&mut log, "7", 200, "application/json", 54);
        log.get(1).cloned().unwrap()
    }

    #[test]
    fn events_build_entries_with_status_size_and_redirect_hops() {
        let mut log = NetLog::default();
        sent(
            &mut log,
            "1",
            "POST",
            "http://olt/login.cgi",
            "Document",
            json!({}),
            Some("user=a&pass=b"),
        );
        // The login answers 302: the same requestId continues to the next hop.
        log.on_event(
            "Network.requestWillBeSent",
            &json!({"requestId": "1", "type": "Document",
                    "request": {"url": "http://olt/main.html", "method": "GET", "headers": {}},
                    "redirectResponse": {"status": 302, "mimeType": "text/html"}}),
        );
        answered(&mut log, "1", 200, "text/html", 2048);
        sent(
            &mut log,
            "2",
            "GET",
            "data:image/png;base64,xx",
            "Image",
            json!({}),
            None,
        );
        log.on_event(
            "Network.loadingFailed",
            &json!({"requestId": "3", "errorText": "net::ERR_FAILED"}),
        );
        let first = log.get(1).unwrap();
        assert_eq!((first.status, first.done), (Some(302), true));
        assert!(first.has_post && first.post.as_deref() == Some("user=a&pass=b"));
        let second = log.get(2).unwrap();
        assert_eq!(
            (second.method.as_str(), second.status, second.size),
            ("GET", Some(200), 2048)
        );
        assert!(
            log.get(3).is_none(),
            "data: URLs are not requests to a server"
        );
    }

    #[test]
    fn the_list_hides_static_files_and_says_what_each_body_carried() {
        let mut log = NetLog::default();
        sent(
            &mut log,
            "1",
            "GET",
            "http://olt/onu.html",
            "Document",
            json!({}),
            None,
        );
        answered(&mut log, "1", 200, "text/html", 900);
        sent(
            &mut log,
            "2",
            "GET",
            "http://olt/app.js",
            "Script",
            json!({}),
            None,
        );
        sent(
            &mut log,
            "3",
            "GET",
            "http://olt/favicon.ico",
            "Other",
            json!({}),
            None,
        );
        sent(
            &mut log,
            "4",
            "POST",
            "http://olt/cgi-bin/onu.cgi",
            "XHR",
            json!({"Content-Type": "application/x-www-form-urlencoded"}),
            Some("sn=HWTC0001&profile=10&vlan=100"),
        );
        answered(&mut log, "4", 200, "application/json", 31);
        let list = log.list(None, false);
        assert!(
            list.contains("#1 GET 200 Document http://olt/onu.html"),
            "{list}"
        );
        assert!(
            list.contains("#4 POST 200 XHR http://olt/cgi-bin/onu.cgi  corpo: form (sn, profile, vlan) → application/json 31 B"),
            "{list}"
        );
        assert!(
            !list.contains("app.js") && !list.contains("favicon"),
            "{list}"
        );
        assert!(
            list.contains("2 arquivo(s) estático(s) oculto(s)"),
            "{list}"
        );
        assert!(log.list(None, true).contains("app.js"));
        let only = log.list(Some("POST"), false);
        assert!(only.contains("#4") && !only.contains("#1 "), "{only}");
        assert!(log
            .list(Some("nada"), false)
            .starts_with("Nenhuma requisição corresponde"));
        log.clear();
        assert!(log
            .list(None, false)
            .starts_with("Nenhuma requisição capturada"));
    }

    #[test]
    fn a_request_is_shown_whole_with_credentials_masked() {
        let e = onu_post();
        let text = describe(&e, Ok(r#"{"ok":true,"data":[{"id":1,"sn":"HWTC0001"}]}"#));
        assert!(
            text.starts_with("#1 POST http://10.0.0.1/api/onu?olt=1&slot=3"),
            "{text}"
        );
        assert!(text.contains("X-CSRF-Token: tok123"), "{text}");
        assert!(
            !text.contains("User-Agent") && text.contains("(+2 do próprio navegador, omitidos)"),
            "{text}"
        );
        assert!(
            text.contains("Cookie: [oculto]") && !text.contains("sid=abc"),
            "{text}"
        );
        assert!(
            text.contains("\"password\": \"[segredo]\"") && !text.contains("s3cr3t"),
            "{text}"
        );
        assert!(text.contains("\"sn\": \"HWTC0001\""), "{text}");
        assert!(
            text.contains("olt = 1") && text.contains("slot = 3"),
            "{text}"
        );
        // serde_json keeps object keys sorted.
        assert!(
            text.contains("Resposta (formato): {data: [{id: number, sn: string} ×1], ok: bool}"),
            "{text}"
        );
        assert!(
            text.contains("Campos que replay troca: password, profile, sn, vlan.id, olt, slot. Ex.: replay request=1 items=[{\"profile\""),
            "{text}"
        );
        let gone = describe(&e, Err("indisponível"));
        assert!(gone.contains("Resposta: indisponível"), "{gone}");
    }

    #[test]
    fn replay_swaps_json_paths_form_fields_and_url_parameters() {
        let e = onu_post();
        let item = |v: Value| v.as_object().cloned().unwrap();
        let (url, body) = apply(
            &e,
            &item(json!({"sn": "HWTC0002", "vlan.id": 200, "slot": 4})),
        )
        .unwrap();
        assert_eq!(url, "http://10.0.0.1/api/onu?olt=1&slot=4");
        let body: Value = serde_json::from_str(&body.unwrap()).unwrap();
        assert_eq!(body["sn"], "HWTC0002");
        assert_eq!(body["vlan"]["id"], 200);
        assert_eq!(body["password"], "s3cr3t", "the captured value is replayed");
        // Nothing to change: the request goes out exactly as captured.
        let (same_url, same_body) = apply(&e, &Map::new()).unwrap();
        assert_eq!((same_url, same_body), (e.url.clone(), e.post.clone()));
        let err = apply(&e, &item(json!({"serial": "x"}))).unwrap_err();
        assert!(
            err.contains("`serial` não existe") && err.contains("profile, sn"),
            "{err}"
        );

        let mut form = e.clone();
        form.url = "http://olt/cgi-bin/onu.cgi".into();
        form.req_headers = vec![(
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into(),
        )];
        form.post = Some("sn=HWTC0001&desc=cliente+um&profile=10".into());
        let (_, body) = apply(&form, &item(json!({"sn": "HWTC 0002/ç", "profile": 11}))).unwrap();
        assert_eq!(
            body.unwrap(),
            "sn=HWTC+0002%2F%C3%A7&desc=cliente+um&profile=11"
        );
    }

    #[test]
    fn form_encoding_round_trips_and_headers_the_browser_owns_are_dropped() {
        for s in ["a b", "ç/ã?=&", "100%", "x+y", ""] {
            assert_eq!(decode(&encode(s)), s);
        }
        assert_eq!(decode("a%2"), "a%2", "a broken escape stays as written");
        assert_eq!(
            decode_pairs("a=1&b=&c&d=x%20y"),
            vec![
                ("a".into(), "1".into()),
                ("b".into(), String::new()),
                ("c".into(), String::new()),
                ("d".into(), "x y".into())
            ]
        );
        for h in [
            "Cookie",
            "Host",
            "Content-Length",
            "Origin",
            "sec-ch-ua",
            ":authority",
            "User-Agent",
        ] {
            assert!(forbidden(h), "{h}");
        }
        for h in [
            "Content-Type",
            "X-CSRF-Token",
            "Accept",
            "Authorization",
            "X-Requested-With",
        ] {
            assert!(!forbidden(h), "{h}");
        }
    }

    #[test]
    fn the_approval_names_the_replay_and_a_replay_never_hides_in_a_batch() {
        // No session: the method is unknown, so the replay counts as a write.
        let a = json!({"action": "replay", "request": 3, "items": [{"sn": "a"}, {"sn": "b"}]});
        assert!(replay_writes(&a));
        assert!(replay_writes(&json!({"action": "replay"})));
        assert_eq!(
            super::super::label(&a).unwrap(),
            "navegador replay #3 × 2 vezes"
        );
        assert_eq!(
            super::super::label(&json!({"action": "network", "filter": "onu"})).unwrap(),
            "navegador network filtro onu"
        );
        let batch = json!({"action": "batch", "steps": [{"action": "network"}, a]});
        let err = super::super::validate_batch_steps(&batch)
            .unwrap_err()
            .to_string();
        assert!(err.contains("`replay` não é permitido"), "{err}");
    }

    #[test]
    fn origins_compare_like_location_origin() {
        assert_eq!(
            origin("http://10.0.0.1/cgi-bin/x?a=1").as_deref(),
            Some("http://10.0.0.1")
        );
        assert_eq!(
            origin("HTTPS://OLT.lan:443/").as_deref(),
            Some("https://olt.lan")
        );
        assert_eq!(
            origin("http://127.0.0.1:8080#x").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            origin("http://admin@10.0.0.1:80/").as_deref(),
            Some("http://10.0.0.1")
        );
        assert_eq!(origin("about:blank"), None);
    }

    /// A fake OLT panel: login cookie on the first page, a JSON API that
    /// wants the CSRF header, and an old-style form post.
    const PANEL: &str = "<html><head><title>OLT</title><meta name=csrf content=tok123></head><body>\
<h1>Cadastro de ONU</h1><input id=sn value=HWTC0001>\
<button id=api onclick=\"fetch('/api/onu',{method:'POST',headers:{'Content-Type':'application/json',\
'X-CSRF-Token':document.querySelector('meta[name=csrf]').content},body:JSON.stringify({sn:sn.value,vlan:{id:100}})})\
.then(r=>r.json()).then(j=>document.title='ok:'+j.saved.sn)\">Salvar</button>\
<form method=post action=/cgi-bin/onu.cgi><input name=sn value=FORM0001><input name=vlan value=100>\
<button id=go>Gravar</button></form></body></html>";

    fn serve_panel(s: std::net::TcpStream, seen: &std::sync::Mutex<Vec<String>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let mut w = s.try_clone().unwrap();
        let mut r = BufReader::new(s);
        let mut first = String::new();
        if r.read_line(&mut first).is_err() {
            return;
        }
        let mut it = first.split_whitespace();
        let (method, path) = (
            it.next().unwrap_or("").to_string(),
            it.next().unwrap_or("").to_string(),
        );
        let mut headers = Vec::new();
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                break;
            }
            if let Some((k, v)) = h.trim_end().split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        let h = |k: &str| {
            headers
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let mut body = vec![0; h("content-length").parse().unwrap_or(0)];
        let _ = r.read_exact(&mut body);
        let body = String::from_utf8_lossy(&body).into_owned();
        let logged_in = h("cookie").contains("sid=abc");
        let (status, ctype, extra, out) = match (method.as_str(), path.as_str()) {
            ("GET", "/") => (
                "200 OK",
                "text/html",
                "Set-Cookie: sid=abc; Path=/\r\n",
                PANEL.to_string(),
            ),
            ("POST", "/api/onu") if logged_in && h("x-csrf-token") == "tok123" => {
                seen.lock().unwrap().push(format!("json {body}"));
                (
                    "200 OK",
                    "application/json",
                    "",
                    format!("{{\"ok\":true,\"saved\":{body}}}"),
                )
            }
            ("POST", "/cgi-bin/onu.cgi") if logged_in => {
                seen.lock()
                    .unwrap()
                    .push(format!("form {body} referer={}", h("referer")));
                (
                    "200 OK",
                    "text/html; charset=utf-8",
                    "",
                    "<html><head><title>Resultado</title><style>p{}</style></head><body><p>ONU cadastrada</p></body></html>".into(),
                )
            }
            _ => ("403 Forbidden", "text/plain", "", "negado".into()),
        };
        let _ = write!(
            w,
            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{out}",
            out.len()
        );
    }

    /// Real Chromium run (`cargo test -p zerith-tools browser_captures --
    /// --ignored`): a panel is driven once by hand, the POST is found in
    /// `network`, and `replay` sends it again for other serial numbers with
    /// the page's cookie and CSRF header.
    #[test]
    #[ignore = "launches the local Chromium/Edge"]
    fn browser_captures_a_panel_post_and_replays_it_for_more_items() {
        use std::sync::{Arc, Mutex};
        use zerith_security::{preset, Mode, Policy};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || serve_panel(s, &log));
            }
        });
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("ZERITH_HOME", home.path());
        std::env::set_var("ZERITH_BROWSER_HEADLESS", "1");
        let policy = Policy::new(
            preset("workspace-write").unwrap(),
            Mode::Bypass,
            home.path(),
        );
        let ws = home.path().to_path_buf();
        let ctx = crate::CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(120),
            timeout: Duration::from_secs(120),
            host: &host,
        };
        let go =
            |a: Value| super::super::run(&a, &ctx, &exec).unwrap_or_else(|e| panic!("{a}: {e}"));
        let base = format!("http://127.0.0.1:{port}");
        go(json!({"action": "navigate", "url": format!("{base}/"), "engine": "chromium"}));
        go(json!({"action": "click", "selector": "#api"}));
        let until = Instant::now() + Duration::from_secs(10);
        while !go(json!({"action": "eval", "expression": "document.title"})).starts_with("ok:") {
            assert!(Instant::now() < until, "the page's own save never finished");
            std::thread::sleep(Duration::from_millis(100));
        }

        let list = go(json!({"action": "network", "filter": "/api/onu"}));
        let row = list
            .lines()
            .find(|l| l.contains("/api/onu"))
            .unwrap_or_else(|| panic!("{list}"));
        assert!(
            row.contains("POST 200 Fetch") && row.contains("corpo: json {sn, vlan}"),
            "{row}"
        );
        let n: u64 = row[1..].split(' ').next().unwrap().parse().unwrap();
        let detail = go(json!({"action": "network", "request": n}));
        assert!(detail.contains("X-CSRF-Token: tok123"), "{detail}");
        assert!(
            detail.contains("Resposta (formato): {ok: bool, saved: {sn: string"),
            "{detail}"
        );
        assert!(
            detail.contains("Campos que replay troca: sn, vlan.id"),
            "{detail}"
        );
        if std::env::var_os("ZERITH_SHOW").is_some() {
            eprintln!("{list}\n----\n{detail}\n----");
        }

        let out = go(json!({"action": "replay", "request": n, "delay_ms": 0,
                            "items": [{"sn": "HWTC0002"}, {"sn": "HWTC0003", "vlan.id": 200}]}));
        assert!(out.contains("2 de 2 enviados: 2 ok"), "{out}");
        assert!(out.contains("200 application/json {\"ok\":true"), "{out}");
        let typo = super::super::run(
            &json!({"action": "replay", "request": n, "items": [{"serial": "x"}]}),
            &ctx,
            &exec,
        )
        .unwrap_err()
        .to_string();
        assert!(typo.contains("`serial` não existe"), "{typo}");

        // The old-style panel: a form post that navigates to its result page.
        go(json!({"action": "network", "clear": true}));
        go(json!({"action": "click", "selector": "#go"}));
        let list = go(json!({"action": "network", "filter": "onu.cgi"}));
        let row = list
            .lines()
            .find(|l| l.contains("onu.cgi"))
            .unwrap_or_else(|| panic!("{list}"));
        assert!(
            row.contains("POST 200 Document") && row.contains("corpo: form (sn, vlan)"),
            "{row}"
        );
        let n: u64 = row[1..].split(' ').next().unwrap().parse().unwrap();
        let out = go(json!({"action": "replay", "request": n, "delay_ms": 0,
                            "items": [{"sn": "FORM0002"}, {"sn": "FORM 0003"}]}));
        assert!(
            out.contains("2 de 2 enviados: 2 ok") && out.contains("text/html ONU cadastrada"),
            "{out}"
        );
        if std::env::var_os("ZERITH_SHOW").is_some() {
            eprintln!(
                "{}\n----\n{list}\n----\n{out}",
                go(json!({"action": "network", "all": true}))
            );
        }
        go(json!({"action": "close"}));

        let seen = seen.lock().unwrap().clone();
        let referer = format!("referer={base}/");
        for want in [
            "json {\"sn\":\"HWTC0001\",\"vlan\":{\"id\":100}}".to_string(),
            "json {\"sn\":\"HWTC0002\",\"vlan\":{\"id\":100}}".into(),
            "json {\"sn\":\"HWTC0003\",\"vlan\":{\"id\":200}}".into(),
            format!("form sn=FORM0001&vlan=100 {referer}"),
            format!("form sn=FORM0002&vlan=100 {referer}"),
            format!("form sn=FORM+0003&vlan=100 {referer}"),
        ] {
            assert!(seen.contains(&want), "missing {want} in {seen:#?}");
        }
        assert_eq!(seen.len(), 6, "{seen:#?}");
    }

    #[test]
    fn bodies_are_recognized_by_type_and_by_look() {
        assert_eq!(parse_body(None, None), Body::None);
        assert!(matches!(parse_body(Some("{\"a\":1}"), None), Body::Json(_)));
        assert!(matches!(parse_body(Some("a=1&b=2"), None), Body::Form(_)));
        assert!(matches!(
            parse_body(
                Some("a=1"),
                Some("application/x-www-form-urlencoded; charset=UTF-8")
            ),
            Body::Form(_)
        ));
        assert_eq!(
            parse_body(Some("--x\r\n"), Some("multipart/form-data; boundary=x")),
            Body::Multipart
        );
        assert!(matches!(
            parse_body(Some("show run"), Some("text/plain")),
            Body::Text(_)
        ));
        assert_eq!(
            shape(&json!({"a": [1, 2], "b": {"c": null}}), 3),
            "{a: [number ×2], b: {c: null}}"
        );
        assert_eq!(
            shape(&json!({"deep": {"x": {"y": {"z": 1}}}}), 2),
            "{deep: {x: {…}}}"
        );
    }
}
