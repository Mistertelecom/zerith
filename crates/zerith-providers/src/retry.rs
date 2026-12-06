//! Bounded retry for the request phase only.
//!
//! A retry happens before the first byte of an answer is read: once a stream
//! started painting text, repeating it would show the answer twice. So this
//! wraps `send`, never the stream loop.

use crate::{Cancel, ProviderError, Result};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Extra attempts after the first. 0 disables retry.
    pub max_retries: u32,
    pub base_ms: u64,
    pub max_ms: u64,
    /// A `Retry-After` longer than this is not waited for: the error goes to
    /// the user, who can decide to wait a minute better than a spinner can.
    pub max_retry_after_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_ms: 500,
            max_ms: 8_000,
            max_retry_after_ms: 30_000,
        }
    }
}

impl RetryPolicy {
    pub fn none() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }

    /// Exponential backoff with full jitter in [delay/2, delay].
    fn backoff(&self, attempt: u32) -> Duration {
        let exp = self
            .base_ms
            .saturating_mul(1u64 << attempt.min(16))
            .min(self.max_ms);
        let half = exp / 2;
        Duration::from_millis(half + jitter(half + 1))
    }
}

/// Stdlib-only randomness: `RandomState` is seeded per instance by the OS.
/// Backoff spread only, never anything security-relevant.
fn jitter(bound: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(bound);
    h.finish() % bound.max(1)
}

/// One failed attempt, kept whole until the retry decision is made: the
/// status, the server's hint and the body all matter (a 402 in-flight budget
/// is not a 402 out of credits).
struct Failure {
    status: Option<u16>,
    retry_after_ms: Option<u64>,
    body: String,
    transport: Option<String>,
    kind: Option<ureq::ErrorKind>,
}

/// A 402 whose body names OpenRouter's concurrent-credits limit. The request
/// itself is fine: it goes through once the calls already in flight settle.
const IN_FLIGHT_MARK: &str = "in_flight_budget_exhausted";
/// How long to wait when the 402 body carries no hint.
const IN_FLIGHT_WAIT_MS: u64 = 15_000;
/// Upper bound for an in-flight wait; the child's own stall watchdog still
/// bounds the whole request.
const IN_FLIGHT_MAX_WAIT_MS: u64 = 180_000;

impl Failure {
    fn of(err: ureq::Error) -> Self {
        match err {
            ureq::Error::Status(status, r) => {
                let retry_after_ms = r.header("retry-after").and_then(parse_retry_after);
                let body = r.into_string().unwrap_or_default();
                Self {
                    status: Some(status),
                    retry_after_ms,
                    body,
                    transport: None,
                    kind: None,
                }
            }
            ureq::Error::Transport(t) => {
                let kind = t.kind();
                Self {
                    status: None,
                    retry_after_ms: None,
                    body: String::new(),
                    transport: Some(t.to_string()),
                    kind: Some(kind),
                }
            }
        }
    }

    /// Whether this attempt may be repeated, and how long to wait. Only what
    /// provably did not reach the model is repeated: a refused connection or
    /// a failed DNS lookup, or a status the server answered with. An I/O
    /// error (reset, read timeout) may come after the body was sent; a second
    /// POST then bills the same request twice, so it goes to the caller.
    fn retry_in(&self, policy: &RetryPolicy, attempt: u32) -> Option<Duration> {
        if attempt >= policy.max_retries {
            return None;
        }
        let Some(status) = self.status else {
            return matches!(
                self.kind,
                Some(ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::Dns)
            )
            .then(|| policy.backoff(attempt));
        };
        let in_flight = status == 402 && self.body.contains(IN_FLIGHT_MARK);
        if !(matches!(status, 408 | 429 | 500..=599) || in_flight) {
            return None;
        }
        let hint = self
            .retry_after_ms
            .or_else(|| retry_after_from_body(&self.body));
        if in_flight {
            // A concurrency limit, not a refusal: wait what the server asks,
            // within a bound. The request is the same, so no double billing.
            return Some(Duration::from_millis(
                hint.unwrap_or(IN_FLIGHT_WAIT_MS).min(IN_FLIGHT_MAX_WAIT_MS),
            ));
        }
        match hint {
            Some(ms) if ms > policy.max_retry_after_ms => None,
            Some(ms) => Some(Duration::from_millis(ms)),
            None => Some(policy.backoff(attempt)),
        }
    }

    fn into_error(self) -> ProviderError {
        match self.status {
            Some(429) => ProviderError::RateLimited {
                retry_after_ms: self
                    .retry_after_ms
                    .or_else(|| retry_after_from_body(&self.body)),
                body: self.body,
            },
            Some(status) => ProviderError::Http {
                status,
                body: self.body,
            },
            None => ProviderError::Transport(self.transport.unwrap_or_default()),
        }
    }
}

/// OpenRouter returns a 402 whose body says "in_flight_budget_exhausted" and
/// puts the hint in `error.metadata.headers`, not always in an HTTP header.
fn retry_after_from_body(body: &str) -> Option<u64> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let headers = v.pointer("/error/metadata/headers")?.as_object()?;
    for (key, value) in headers {
        if !key.eq_ignore_ascii_case("retry-after") {
            continue;
        }
        if let Some(s) = value.as_str() {
            if let Some(ms) = parse_retry_after(s) {
                return Some(ms);
            }
        }
        if let Some(n) = value.as_u64() {
            return Some(n.saturating_mul(1000));
        }
    }
    None
}

/// Seconds only; the HTTP-date form is rare from APIs and treated as absent.
fn parse_retry_after(v: &str) -> Option<u64> {
    v.trim()
        .parse::<f64>()
        .ok()
        .filter(|s| *s >= 0.0)
        .map(|s| (s * 1000.0) as u64)
}

/// Sleeps in short slices so a cancel during backoff is honoured quickly.
fn sleep(d: Duration, cancel: &Cancel) -> Result<()> {
    let deadline = std::time::Instant::now() + d;
    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(());
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(25)));
    }
}

/// Runs one blocking HTTP call on a worker thread and polls `cancel` every
/// 50 ms while waiting for the response headers/first byte so a stalled
/// endpoint can be cancelled immediately instead of blocking until timeout.
fn run_attempt<F>(
    cancel: &Cancel,
    call: F,
) -> Result<std::result::Result<ureq::Response, ureq::Error>>
where
    F: FnOnce() -> std::result::Result<ureq::Response, ureq::Error> + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(call());
    });
    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(res) => {
                if cancel.is_cancelled() {
                    return Err(ProviderError::Cancelled);
                }
                return Ok(res);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ProviderError::Transport(
                    "request worker exited unexpectedly".into(),
                ));
            }
        }
    }
}

pub(crate) fn send<F>(
    policy: &RetryPolicy,
    cancel: &Cancel,
    mut build: impl FnMut() -> F,
) -> Result<ureq::Response>
where
    F: FnOnce() -> std::result::Result<ureq::Response, ureq::Error> + Send + 'static,
{
    let mut attempt = 0;
    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let call = build();
        let err = match run_attempt(cancel, call)? {
            Ok(r) => return Ok(r),
            Err(e) => e,
        };
        let failure = Failure::of(err);
        match failure.retry_in(policy, attempt) {
            Some(d) => {
                sleep(d, cancel)?;
                attempt += 1;
            }
            None => return Err(failure.into_error()),
        }
    }
}

/// A 4xx/5xx is a provider answer, not a transport bug: keep the body so the
/// caller can show what the endpoint actually said.
pub(crate) fn map_err(e: ureq::Error) -> ProviderError {
    Failure::of(e).into_error()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_stays_bounded_and_keeps_half_the_delay() {
        let p = RetryPolicy::default();
        for attempt in 0..10 {
            let d = p.backoff(attempt).as_millis() as u64;
            let exp = (p.base_ms << attempt).min(p.max_ms);
            assert!(d >= exp / 2 && d <= exp, "attempt {attempt}: {d}");
        }
    }

    #[test]
    fn retry_after_is_read_in_seconds() {
        assert_eq!(parse_retry_after("2"), Some(2000));
        assert_eq!(parse_retry_after("0.5"), Some(500));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
    }

    /// A server that reads each request and then hangs up (`close`) or goes
    /// silent past the read timeout: the POST reached it, so it is sent once.
    #[test]
    #[allow(clippy::result_large_err)]
    fn a_post_that_reached_the_server_is_never_sent_twice() {
        use std::io::{BufRead, BufReader, Read};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        for silent in [false, true] {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/x", l.local_addr().unwrap());
            let hits = Arc::new(AtomicUsize::new(0));
            let h = hits.clone();
            std::thread::spawn(move || {
                for s in l.incoming().flatten() {
                    h.fetch_add(1, Ordering::SeqCst);
                    let mut r = BufReader::new(s);
                    let mut len = 0;
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let _ = r.read_exact(&mut vec![0; len]);
                    if silent {
                        std::thread::sleep(Duration::from_millis(800));
                    }
                }
            });
            let agent = ureq::AgentBuilder::new()
                .timeout_read(Duration::from_millis(200))
                .build();
            let fast = RetryPolicy {
                max_retries: 3,
                base_ms: 1,
                max_ms: 2,
                max_retry_after_ms: 10,
            };
            let r = send(&fast, &Cancel::default(), || {
                let agent = agent.clone();
                let url = url.clone();
                move || agent.post(&url).send_string("{\"a\":1}")
            });
            assert!(matches!(r, Err(ProviderError::Transport(_))), "{silent}");
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(hits.load(Ordering::SeqCst), 1, "silent={silent}");
        }
    }

    #[test]
    #[allow(clippy::result_large_err)]
    fn cancels_while_waiting_for_first_byte() {
        use std::io::{BufRead, BufReader, Read};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", l.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            if let Ok((s, _)) = l.accept() {
                let mut r = BufReader::new(s);
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let _ = r.read_exact(&mut vec![0; len]);
                std::thread::sleep(Duration::from_secs(5));
            }
        });

        let cancel = Cancel::default();
        let cancel_bg = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            cancel_bg.cancel();
        });

        let agent = ureq::AgentBuilder::new()
            .timeout_read(Duration::from_secs(5))
            .build();
        let start = std::time::Instant::now();
        let r = send(&RetryPolicy::none(), &cancel, || {
            let agent = agent.clone();
            let url = url.clone();
            move || agent.post(&url).send_string("{\"a\":1}")
        });
        let elapsed = start.elapsed();
        drop(server);
        assert!(matches!(r, Err(ProviderError::Cancelled)), "{r:?}");
        assert!(
            elapsed < Duration::from_millis(1000),
            "cancellation took too long: {elapsed:?}"
        );
    }

    /// One request per connection; answers with `responses` in order, then
    /// 200. Returns the URL and how many requests arrived.
    fn scripted(
        responses: Vec<(String, String)>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", l.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        std::thread::spawn(move || {
            for conn in l.incoming().flatten() {
                let n = h.fetch_add(1, Ordering::SeqCst);
                let mut sock = conn;
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let _ = r.read_exact(&mut vec![0; len]);
                let (status, body) = responses
                    .get(n)
                    .cloned()
                    .unwrap_or_else(|| ("200 OK".to_string(), "{}".to_string()));
                let _ = write!(
                    sock,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, hits)
    }

    #[test]
    #[allow(clippy::result_large_err)]
    fn a_402_in_flight_budget_retries_after_the_body_hint() {
        use std::sync::atomic::Ordering;
        let body = r#"{"error":{"message":"would exceed your available credits","code":402,"metadata":{"reason":"in_flight_budget_exhausted","headers":{"Retry-After":"0.05"}}}}"#;
        let (url, hits) = scripted(vec![("402 Payment Required".into(), body.into())]);
        let fast = RetryPolicy {
            max_retries: 2,
            base_ms: 1,
            max_ms: 2,
            // The hint is longer than this and still honored: it is a
            // concurrency limit, not the "server asked too long" case.
            max_retry_after_ms: 10,
        };
        let agent = ureq::AgentBuilder::new().build();
        let started = std::time::Instant::now();
        let r = send(&fast, &Cancel::default(), || {
            let agent = agent.clone();
            let url = url.clone();
            move || agent.post(&url).send_string("{}")
        });
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(
            started.elapsed() >= Duration::from_millis(40),
            "waited the body hint"
        );
    }

    #[test]
    #[allow(clippy::result_large_err)]
    fn a_402_that_is_not_about_in_flight_credits_surfaces_at_once() {
        use std::sync::atomic::Ordering;
        let body = r#"{"error":{"message":"insufficient credits"}}"#;
        let (url, hits) = scripted(vec![("402 Payment Required".into(), body.into())]);
        let fast = RetryPolicy {
            max_retries: 3,
            base_ms: 1,
            max_ms: 2,
            max_retry_after_ms: 10,
        };
        let agent = ureq::AgentBuilder::new().build();
        let r = send(&fast, &Cancel::default(), || {
            let agent = agent.clone();
            let url = url.clone();
            move || agent.post(&url).send_string("{}")
        });
        match r {
            Err(ProviderError::Http { status, body }) => {
                assert_eq!(status, 402);
                assert!(body.contains("insufficient credits"), "{body}");
            }
            other => panic!("expected the provider error, got {other:?}"),
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "a real refusal is not retried"
        );
    }
}
