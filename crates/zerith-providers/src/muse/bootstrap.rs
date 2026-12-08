//! From login cookies to Noise tokens: `GET /api/session` (rotates the
//! short-lived cookies, says which VM is ours), `POST /api/hatch/vm/wake`,
//! `POST /api/hatch/token` and `POST /api/hatch/noise-notary-token`.
//!
//! Sequence and bodies from manishkumar1601/muse-ai-api
//! `src/bootstrap/session.ts` (MIT) and DaBinBinah/muse-bridge
//! `upstream/muse.py` (MIT); the lease / HTML-scrape fallback for an account
//! whose `/api/session` names no VM comes from the former.
//!
//! TLS: this is plain `ureq` (rustls), with the login browser's User-Agent and
//! client hints. The session cookies are bound to that UA; muse-bridge and
//! muse2api reach `/api/session` and `wake` with a non-Chrome TLS stack, but
//! muse-ai-api reports `403 Forbidden` on `/api/hatch/*` when the TLS
//! fingerprint is not Chrome's. So a 403 here is not an expired login: the
//! caller retries the same calls from inside a real browser
//! ([`super::cdp::bootstrap_in_browser`]), which has Chrome's fingerprint by
//! construction, instead of faking a JA3 in Rust.

use super::MuseSecret;
use serde_json::{json, Value};
use std::time::Duration;

pub const SITE: &str = "https://muse.ai";

#[derive(Debug)]
pub enum BootError {
    /// 401: the login is gone; only a new login helps.
    LoginLost(String),
    /// 403 and friends: a fingerprint, region or plan refusal. Worth one try
    /// from the browser.
    Refused {
        status: u16,
        body: String,
    },
    Transport(String),
    Malformed(String),
}

impl std::fmt::Display for BootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BootError::LoginLost(m) => write!(f, "login do Muse expirou ({m}); entre de novo"),
            BootError::Refused { status, body } => {
                write!(f, "muse.ai recusou (http {status}): {body}")
            }
            BootError::Transport(m) => write!(f, "muse.ai inacessível: {m}"),
            BootError::Malformed(m) => write!(f, "resposta inesperada do muse.ai: {m}"),
        }
    }
}

/// What the Noise WebSocket needs.
#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub vm_id: String,
    pub gateway_url: String,
    pub auth_token: String,
    pub notary_token: String,
}

/// The tokens open the account's VM: `{:?}` (a test failure, a log line)
/// shows that they are there, never their value.
impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("vm_id", &self.vm_id)
            .field("gateway_url", &self.gateway_url)
            .field("auth_token", &"***")
            .field("notary_token", &"***")
            .finish()
    }
}

/// Default when the login was pasted without a User-Agent: a current Chrome
/// on this OS. A session minted by a different browser may then be refused.
pub fn default_user_agent() -> &'static str {
    if cfg!(windows) {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36"
    } else if cfg!(target_os = "macos") {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36"
    } else {
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36"
    }
}

/// The client hints a Chromium with this UA sends, when the login browser's
/// own were not captured.
pub fn client_hints(ua: &str) -> (String, String) {
    let major = ua
        .split("Chrome/")
        .nth(1)
        .and_then(|r| r.split('.').next())
        .filter(|v| v.chars().all(|c| c.is_ascii_digit()) && !v.is_empty())
        .unwrap_or("143");
    let brand = match ua.split("Edg/").nth(1) {
        Some(_) => "Microsoft Edge",
        None => "Google Chrome",
    };
    let platform = if ua.contains("Windows") {
        "\"Windows\""
    } else if ua.contains("Mac OS X") {
        "\"macOS\""
    } else {
        "\"Linux\""
    };
    (
        format!("\"Chromium\";v=\"{major}\", \"{brand}\";v=\"{major}\", \"Not A(Brand\";v=\"99\""),
        platform.to_string(),
    )
}

/// The browser-like headers every muse.ai call carries.
pub fn browser_headers(secret: &MuseSecret) -> Vec<(&'static str, String)> {
    let ua = secret
        .user_agent
        .clone()
        .unwrap_or_else(|| default_user_agent().to_string());
    let (hints, platform) = client_hints(&ua);
    vec![
        ("User-Agent", ua),
        ("sec-ch-ua", secret.sec_ch_ua.clone().unwrap_or(hints)),
        ("sec-ch-ua-mobile", "?0".into()),
        (
            "sec-ch-ua-platform",
            secret.platform.clone().unwrap_or(platform),
        ),
        ("Origin", SITE.into()),
    ]
}

/// `Set-Cookie: name=value; Path=/; ...` → `(name, value)`; empty values
/// (deletions) are skipped, as the references do.
pub fn parse_set_cookie(header: &str) -> Option<(String, String)> {
    let pair = header.split(';').next()?.trim();
    let (name, value) = pair.split_once('=')?;
    let (name, value) = (name.trim(), value.trim().trim_matches('"'));
    (!name.is_empty() && !value.is_empty()).then(|| (name.to_string(), value.to_string()))
}

struct Http<'a> {
    agent: ureq::Agent,
    secret: &'a mut MuseSecret,
}

impl Http<'_> {
    fn call(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, String), BootError> {
        let mut req = self
            .agent
            .request(method, &format!("{SITE}{path}"))
            .set("Accept", "application/json, text/plain, */*")
            .set("Referer", &format!("{SITE}/"))
            .set("Sec-Fetch-Site", "same-origin")
            .set("Sec-Fetch-Mode", "cors")
            .set("Sec-Fetch-Dest", "empty")
            .set("Cookie", &self.secret.cookie_header());
        for (k, v) in browser_headers(self.secret) {
            req = req.set(k, &v);
        }
        let res = match body {
            Some(b) => req
                .set("Content-Type", "application/json")
                .send_string(&b.to_string()),
            None => req.call(),
        };
        let resp = match res {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(BootError::Transport(super::redact(&e.to_string()))),
        };
        for h in resp.all("set-cookie") {
            if let Some((k, v)) = parse_set_cookie(h) {
                self.secret.cookies.insert(k, v);
            }
        }
        super::remember(self.secret);
        let status = resp.status();
        let text = resp.into_string().unwrap_or_default();
        Ok((status, text))
    }

    fn json(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, BootError> {
        let (status, text) = self.call(method, path, body)?;
        check(path, status, &text)?;
        serde_json::from_str(&text)
            .map_err(|_| BootError::Malformed(format!("{path} não respondeu JSON")))
    }
}

fn snippet(text: &str) -> String {
    super::redact(&text.chars().take(200).collect::<String>())
}

fn check(path: &str, status: u16, text: &str) -> Result<(), BootError> {
    match status {
        200..=299 => Ok(()),
        401 => Err(BootError::LoginLost(format!("{path}: http 401"))),
        _ => Err(BootError::Refused {
            status,
            body: format!("{path}: {}", snippet(text)),
        }),
    }
}

/// `activeGatewayUrl":"wss://<uuid>.metaaivm.com/"` in the app's HTML.
pub fn scrape_vm(html: &str) -> Option<(String, String)> {
    let key = "activeGatewayUrl\"";
    let mut from = 0;
    while let Some(i) = html[from..].find(key) {
        let rest = html[from + i + key.len()..].trim_start();
        from += i + key.len();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('"') else {
            continue;
        };
        let Some(end) = rest.find('"') else {
            continue;
        };
        if let Some(vm) = vm_from_gateway(&rest[..end]) {
            return Some((vm, rest[..end].to_string()));
        }
    }
    None
}

/// `wss://<36-char id>.metaaivm.com/` → the id.
pub fn vm_from_gateway(url: &str) -> Option<String> {
    let host = url.strip_prefix("wss://")?.trim_end_matches('/');
    let id = host.strip_suffix(".metaaivm.com")?;
    (id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
        .then(|| id.to_string())
}

pub fn gateway_for(vm_id: &str) -> String {
    format!("wss://{vm_id}.metaaivm.com/")
}

/// Which VM is ours: `/api/session` (rotating cookies on the way), else a
/// lease, else the app's HTML.
fn resolve_vm(http: &mut Http<'_>) -> Result<(String, String), BootError> {
    let session = http.json("GET", "/api/session", None)?;
    let vm = session["vm_id"].as_str().filter(|v| !v.is_empty());
    if let (Some(vm), "assigned") = (vm, session["status"].as_str().unwrap_or("")) {
        let gw = session["gateway_url"]
            .as_str()
            .or_else(|| session["gatewayUrl"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| gateway_for(vm));
        return Ok((vm.to_string(), gw));
    }
    if let Ok(lease) = http.json(
        "POST",
        "/api/hatch/lease-vm",
        Some(&json!({"vmType": "standard"})),
    ) {
        if let (Some("assigned"), Some(gw), Some(vm)) = (
            lease["status"].as_str(),
            lease["gatewayUrl"].as_str(),
            lease["vmName"].as_str(),
        ) {
            return Ok((vm.to_string(), gw.to_string()));
        }
    }
    let (status, html) = http.call("GET", "/", None)?;
    check("/", status, &html)?;
    if let Some(found) = scrape_vm(&html) {
        return Ok(found);
    }
    match vm {
        Some(vm) => Ok((vm.to_string(), gateway_for(vm))),
        None => Err(BootError::Malformed(format!(
            "a conta não tem um workspace atribuído (status {})",
            session["status"].as_str().unwrap_or("?")
        ))),
    }
}

/// The four calls, direct. Rotated cookies land in `secret` either way.
pub fn bootstrap_direct(secret: &mut MuseSecret, timeout: Duration) -> Result<Tokens, BootError> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(timeout.min(Duration::from_secs(15)))
        .timeout_read(timeout)
        .timeout_write(timeout)
        .redirects(0)
        .build();
    let mut http = Http { agent, secret };
    let (vm_id, gateway_url) = resolve_vm(&mut http)?;
    // a sleeping VM answers the WebSocket slowly or not at all; the wake is
    // best-effort (the session state, not this 200, says it woke)
    match http.call(
        "POST",
        "/api/hatch/vm/wake",
        Some(&json!({
            "vm_id": vm_id,
            "retry_count": 0,
            "connect_attempt_id": super::uuid_v4(),
        })),
    ) {
        Ok((401, _)) => return Err(BootError::LoginLost("/api/hatch/vm/wake: http 401".into())),
        Ok(_) | Err(BootError::Transport(_)) => {}
        Err(e) => return Err(e),
    }
    let token = http.json(
        "POST",
        "/api/hatch/token",
        Some(&json!({"vmAddress": gateway_url, "vmName": vm_id})),
    )?;
    let auth_token = token["token"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| BootError::Malformed("/api/hatch/token sem 'token'".into()))?
        .to_string();
    let notary = http.json(
        "POST",
        "/api/hatch/noise-notary-token",
        Some(&json!({"vmName": vm_id})),
    )?;
    let notary_token = notary["notaryToken"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            BootError::Malformed("/api/hatch/noise-notary-token sem 'notaryToken'".into())
        })?
        .to_string();
    Ok(Tokens {
        vm_id,
        gateway_url,
        auth_token,
        notary_token,
    })
}

/// `exp` of a JWT-shaped token, if it is one. Hatch's auth token is an EdDSA
/// JWT that lives "a few hours" (muse-ai-api troubleshooting notes).
pub fn jwt_exp(token: &str) -> Option<i64> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()?["exp"].as_i64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_cookie_headers_are_harvested() {
        assert_eq!(
            parse_set_cookie("hatch_vml=abc.def; Path=/; Expires=Wed, 09 Dec 2026 10:00:00 GMT; HttpOnly; Secure"),
            Some(("hatch_vml".into(), "abc.def".into()))
        );
        assert_eq!(parse_set_cookie("hatch_gw=; Max-Age=0"), None);
        assert_eq!(parse_set_cookie("garbage"), None);
    }

    #[test]
    fn the_vm_comes_from_the_gateway_url_or_the_html() {
        let id = "0f3a2b1c-aaaa-bbbb-cccc-0123456789ab";
        assert_eq!(vm_from_gateway(&gateway_for(id)).as_deref(), Some(id));
        assert_eq!(vm_from_gateway("wss://evil.example.com/"), None);
        let html = format!(
            r#"<script>window.x={{"foo":1,"activeGatewayUrl" : "wss://{id}.metaaivm.com/"}}</script>"#
        );
        assert_eq!(scrape_vm(&html), Some((id.to_string(), gateway_for(id))));
        assert_eq!(
            scrape_vm("activeGatewayUrl\":\"wss://nope.metaaivm.com/\""),
            None
        );
    }

    #[test]
    fn client_hints_follow_the_user_agent() {
        let (hints, platform) = client_hints("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36 Edg/142.0.0.0");
        assert!(hints.contains("\"Microsoft Edge\";v=\"142\""));
        assert_eq!(platform, "\"Windows\"");
        let (hints, platform) = client_hints(default_user_agent());
        assert!(hints.contains("Google Chrome") || hints.contains("Chromium"));
        assert!(platform.starts_with('"'));
    }

    #[test]
    fn jwt_expiry_is_read_when_present() {
        use base64::Engine as _;
        let payload =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"exp":1900000000}"#);
        assert_eq!(
            jwt_exp(&format!("eyJhbGciOiJFZERTQSJ9.{payload}.sig")),
            Some(1_900_000_000)
        );
        assert_eq!(jwt_exp("opaque-token"), None);
    }
}
