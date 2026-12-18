//! Local HTTP server of the mobile backend: loopback only, one thread per
//! connection, one request per connection (SSE keeps its connection open until
//! the terminal event is delivered, the client goes away or the heartbeat
//! write fails).
//!
//! [`MobileServer`] is what `zerith mobile serve` runs; tests start it on an
//! ephemeral port (`127.0.0.1:0`) and talk real HTTP/SSE to it.

use std::io::Write;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::json;

use crate::api::{self, RouteOutcome};
use crate::config::{local_url, parse_loopback_bind};
use crate::engine::RuntimeExecutor;
use crate::gateway::{start_connector, ConnectorHandle, ConnectorOptions};
use crate::http::{self, Request};
use crate::hub::{MobileHub, SseStep};
use crate::types::is_terminal_kind;

/// Heartbeat of the local SSE stream (`: ping`). The gateway adds its own
/// heartbeat for the device-facing stream.
pub const SSE_HEARTBEAT: Duration = Duration::from_secs(15);
/// Upper bound of simultaneous connections (SSE streams included).
pub const MAX_CONNECTIONS: usize = 256;

/// Running local HTTP server. Dropping it stops the accept loop and wakes a
/// blocked `accept` with a dummy loopback connection.
pub struct MobileServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl MobileServer {
    /// Binds the configured loopback address and starts accepting.
    pub fn start(hub: MobileHub) -> Result<Self, String> {
        let addr = parse_loopback_bind(&hub.config.bind_text())?;
        let listener = TcpListener::bind(addr)
            .map_err(|e| format!("não foi possível ouvir em {addr}: {e}"))?;
        Self::start_on(listener, hub)
    }

    /// Starts on an already-bound listener (tests bind `127.0.0.1:0`).
    pub fn start_on(listener: TcpListener, hub: MobileHub) -> Result<Self, String> {
        let addr = listener
            .local_addr()
            .map_err(|e| format!("não foi possível ler o endereço local: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let join = std::thread::Builder::new()
            .name("zerith-mobile-http".into())
            .spawn(move || accept_loop(listener, hub, stop_thread))
            .map_err(|e| format!("não foi possível iniciar a thread HTTP: {e}"))?;
        Ok(Self {
            addr,
            stop,
            join: Some(join),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port>` (or `http://[::1]:<port>`).
    pub fn url(&self) -> String {
        local_url(&self.addr)
    }

    /// Stops accepting and joins the accept thread (connections in flight end
    /// on their own; SSE streams finish when their turn ends or the client
    /// disconnects).
    pub fn stop(&mut self) {
        if self.join.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept().
        let _ = TcpStream::connect(self.addr);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for MobileServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: TcpListener, hub: MobileHub, stop: Arc<AtomicBool>) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let stream = match stream {
            Ok(s) => s,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            let mut s = stream;
            let _ = http::write_json(
                &mut s,
                503,
                &json!({"error": "API local ocupada; tente novamente.", "code": "gateway_unavailable"}),
            );
            continue;
        }
        let _ = stream.set_nodelay(true);
        let hub = hub.clone();
        let active_thread = active.clone();
        let spawned = std::thread::Builder::new()
            .name("zerith-mobile-conn".into())
            .spawn(move || {
                handle_conn(&hub, stream);
                active_thread.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn handle_conn(hub: &MobileHub, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(http::READ_DEADLINE));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(20)));
    let req = match http::read_request(&mut stream) {
        Ok(r) => r,
        Err(Some(e)) => {
            let code = match e.status {
                403 => "forbidden",
                _ => "bad_request",
            };
            let _ = http::write_json(
                &mut stream,
                e.status,
                &json!({"error": e.msg, "code": code}),
            );
            finish(stream);
            return;
        }
        Err(None) => return,
    };
    // The API is loopback-only and unauthenticated: refuse browser traffic
    // (Origin/Sec-Fetch-Site) and non-loopback Host (DNS rebinding) before any
    // route runs. See `http::validate_local_request`.
    if let Err(e) = http::validate_local_request(&req) {
        let _ = http::write_json(
            &mut stream,
            e.status,
            &json!({"error": e.msg, "code": "forbidden"}),
        );
        finish(stream);
        return;
    }
    match api::handle(hub, &req) {
        RouteOutcome::Json { status, body } => {
            let _ = http::write_json(&mut stream, status, &body);
            finish(stream);
        }
        RouteOutcome::Empty(status) => {
            let _ = http::write_empty(&mut stream, status);
            finish(stream);
        }
        RouteOutcome::Sse { turn_id, after } => {
            serve_sse(&mut stream, hub, &turn_id, after);
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// Closes the write side and drains a little of what is left (bounded) so
/// Windows does not send an RST over the response on early errors.
fn finish(mut stream: TcpStream) {
    use std::io::Read;
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut buf = [0u8; 4096];
    let mut total = 0;
    while total < 65_536 {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
}

/// Streams one turn as Server-Sent Events: replays everything after `after`
/// from the local buffer, then follows the turn until its terminal event is
/// written (then the connection closes), sending `: ping` every
/// [`SSE_HEARTBEAT`] while idle. A disconnected client is detected on the
/// next write and simply ends the loop.
fn serve_sse(stream: &mut TcpStream, hub: &MobileHub, turn_id: &str, after: u64) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    if http::write_sse_head(stream).is_err() {
        return;
    }
    let mut last = after;
    loop {
        match hub.next_sse(turn_id, last, SSE_HEARTBEAT) {
            Some(SseStep::Events(batch)) => {
                let mut terminal = false;
                for ev in &batch {
                    if ev.seq <= last {
                        continue;
                    }
                    if stream
                        .write_all(ev.to_sse().as_bytes())
                        .and_then(|_| stream.flush())
                        .is_err()
                    {
                        return;
                    }
                    last = ev.seq;
                    if is_terminal_kind(&ev.kind) {
                        terminal = true;
                    }
                }
                if terminal {
                    return;
                }
            }
            Some(SseStep::Heartbeat) => {
                if stream
                    .write_all(b": ping\n\n")
                    .and_then(|_| stream.flush())
                    .is_err()
                {
                    return;
                }
            }
            Some(SseStep::Ended) | None => return,
        }
    }
}

/// Runs `zerith mobile serve` until the process is killed (Ctrl+C). Prints
/// clear startup logs (never the token) and starts the gateway connector when
/// gateway + token are configured.
pub fn serve(paths: zerith_core::Paths, config: crate::config::MobileConfig) -> Result<(), String> {
    if let Some(ws) = config.workspace.as_deref() {
        crate::config::validate_explicit_workspace(ws)?;
    }
    // Fail before opening sockets/threads on a non-loopback bind.
    parse_loopback_bind(&config.bind_text())?;

    let hub = MobileHub::new(paths.clone(), config, Arc::new(RuntimeExecutor));
    let server = MobileServer::start(hub.clone())?;
    let url = server.url();
    eprintln!("zerith mobile: API local ouvindo em {url}");
    eprintln!(
        "zerith mobile: workspace padrão: {}",
        hub.default_workspace.display()
    );
    eprintln!("zerith mobile: banco de sessões: {}", paths.db().display());
    eprintln!(
        "zerith mobile: agente {:?}, versão {}",
        hub.config.agent_name(),
        zerith_core::VERSION
    );
    let _connector: Option<ConnectorHandle> = match &hub.outbox {
        Some(_) if hub.config.connector_configured() => {
            let gateway = hub.config.gateway_url().unwrap_or_default();
            eprintln!("zerith mobile: conector de gateway configurado para {gateway}");
            match start_connector(&hub, &url, ConnectorOptions::default()) {
                Ok(handle) => Some(handle),
                Err(e) => {
                    eprintln!("zerith mobile: conector de gateway NÃO iniciado: {e}");
                    None
                }
            }
        }
        _ => {
            eprintln!(
                "zerith mobile: conector de gateway não configurado (defina gateway e token em mobile.toml ou --gateway/--token); pareamento pelo gateway indisponível"
            );
            None
        }
    };
    eprintln!("zerith mobile: pronto. Pressione Ctrl+C para encerrar.");
    // The accept loop and connector threads keep running; serve only returns
    // by process termination (or a future shutdown hook).
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Blocking one-shot HTTP helper used by `pair`/`status`: sends a request to
/// the local API and returns `(status, body)`; non-2xx statuses are returned,
/// transport failures are `Err`.
pub fn local_request(
    method: &str,
    url: &str,
    body: Option<&serde_json::Value>,
) -> Result<(u16, String), String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(3))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(10))
        .redirects(0)
        .build();
    let req = agent.request(method, url).set("Accept", "application/json");
    let response = match body {
        Some(b) => req
            .set("Content-Type", "application/json")
            .send_string(&b.to_string()),
        None if method == "GET" => req.call(),
        None => req.send_string(""),
    };
    let finish = |resp: ureq::Response| -> (u16, String) {
        (resp.status(), resp.into_string().unwrap_or_default())
    };
    match response {
        Ok(resp) => Ok(finish(resp)),
        Err(ureq::Error::Status(_, resp)) => Ok(finish(resp)),
        Err(ureq::Error::Transport(t)) => Err(t.to_string()),
    }
}

/// Reads the local API's `{error, code}` envelope into a readable line.
pub fn error_from_body(status: u16, body: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(v) if v.get("error").and_then(|e| e.as_str()).is_some() => {
            let error = v["error"].as_str().unwrap_or("erro");
            match v.get("code").and_then(|c| c.as_str()) {
                Some(code) => format!("{error} ({code})"),
                None => error.to_string(),
            }
        }
        _ => format!("HTTP {status}"),
    }
}

/// Parses a raw HTTP request (re-exported for tests that build a fake relay).
pub fn parse_test_request(stream: &mut TcpStream) -> Result<Request, Option<http::HttpError>> {
    http::read_request(stream)
}
