//! Native pure-Rust SSH2 client and multi-hop `direct-tcpip` jump-host layer via `russh`.
//!
//! Replaces OS `ssh` / `plink` / `SSH_ASKPASS` subprocesses on Windows/Linux/macOS for:
//! - Multi-hop `jump_host` TCP reachability probing ([`probe_tcp_via_ssh_jump`])
//! - Interactive PTY shell sessions ([`open_interactive_shell`])
//!
//! Supports `~/.ssh/config` aliases (including `HostName`, `Port`, `User`,
//! `IdentityFile`, `ProxyJump`), public-key auth, password auth, and
//! keyboard-interactive auth, while cleanly flagging `ProxyCommand`,
//! encrypted keys without a passphrase, or legacy algorithm mismatches for
//! fallback to the OS `ssh` binary.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use russh::client::{self, AuthResult, Config, Handle, Handler, KeyboardInteractiveAuthResponse};
use russh::keys::{self, PrivateKeyWithHashAlg};
use russh::ChannelMsg;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc as tokio_mpsc, oneshot, Mutex as TokioMutex};
use tokio::time::timeout;
use zerith_providers::Cancel;

use super::parse_jump_host_target;

fn ssh_rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("zerith-ssh")
            .enable_all()
            .build()
            .expect("zerith-ssh tokio runtime")
    })
}

/// One hop along an SSH connection path (either a jump host or the target device).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHop {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    pub identity_file: Option<PathBuf>,
}

/// Subset of `~/.ssh/config` directives resolved for a host alias.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshConfigMatch {
    pub hostname: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub identity_file: Option<PathBuf>,
    pub proxy_jump: Option<String>,
    pub has_proxy_command: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JumpProbeOutcome {
    Reachable {
        rtt_ms: u64,
        banner: Option<String>,
    },
    Unreachable {
        detail: String,
    },
    AuthBlocked {
        jump_host: String,
        jump_port: u16,
        detail: String,
    },
    FallbackToOsSsh {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshOpenError {
    FallbackToOsSsh(String),
    AuthFailed(String),
    ConnectFailed(String),
}

impl std::fmt::Display for SshOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FallbackToOsSsh(r) | Self::AuthFailed(r) | Self::ConnectFailed(r) => {
                f.write_str(r)
            }
        }
    }
}

pub struct NativeSshStream {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub alive: Arc<AtomicBool>,
    pub exit_code: Arc<AtomicI32>,
    pub shutdown: oneshot::Sender<()>,
    pub banner_note: Option<String>,
}

struct NativeSshReader {
    rx: std_mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    offset: usize,
}

impl Read for NativeSshReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.offset >= self.pending.len() {
            match self.rx.recv() {
                Ok(chunk) if chunk.is_empty() => continue,
                Ok(chunk) => {
                    self.pending = chunk;
                    self.offset = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let avail = &self.pending[self.offset..];
        let n = avail.len().min(buf.len());
        buf[..n].copy_from_slice(&avail[..n]);
        self.offset += n;
        if self.offset >= self.pending.len() {
            self.pending.clear();
            self.offset = 0;
        }
        Ok(n)
    }
}

struct NativeSshWriter {
    tx: tokio_mpsc::UnboundedSender<Vec<u8>>,
}

impl Write for NativeSshWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.tx.send(buf.to_vec()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "ssh channel closed")
        })?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct ZerithSshHandler {
    banner: Arc<TokioMutex<Option<String>>>,
}

impl Handler for ZerithSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        Ok(true)
    }

    async fn auth_banner(
        &mut self,
        banner: &str,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        let trimmed = banner.trim();
        if !trimmed.is_empty() {
            let mut g = self.banner.lock().await;
            let entry = g.get_or_insert_with(String::new);
            if entry.len() < 4096 {
                if !entry.is_empty() {
                    entry.push('\n');
                }
                entry.push_str(trimmed);
            }
        }
        Ok(())
    }
}

fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

pub(super) fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches(['"', '\'']);
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = user_home_dir() {
            return home.join(rest);
        }
    } else if trimmed == "~" {
        if let Some(home) = user_home_dir() {
            return home;
        }
    }
    PathBuf::from(trimmed)
}

fn ssh_host_pattern_matches(pattern: &str, host: &str) -> bool {
    let p = pattern.trim();
    if p == "*" || p.eq_ignore_ascii_case(host) {
        return true;
    }
    if !p.contains('*') && !p.contains('?') {
        return false;
    }
    // Simple glob match (`*` / `?`, case-insensitive).
    let pb: Vec<char> = p.to_ascii_lowercase().chars().collect();
    let hb: Vec<char> = host.to_ascii_lowercase().chars().collect();
    let (mut pi, mut hi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_hi = 0usize;
    while hi < hb.len() {
        if pi < pb.len() && (pb[pi] == '?' || pb[pi] == hb[hi]) {
            pi += 1;
            hi += 1;
        } else if pi < pb.len() && pb[pi] == '*' {
            star_pi = Some(pi);
            star_hi = hi;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_hi += 1;
            hi = star_hi;
        } else {
            return false;
        }
    }
    while pi < pb.len() && pb[pi] == '*' {
        pi += 1;
    }
    pi == pb.len()
}

/// Parses OpenSSH config text using first-match-wins semantics for `target`.
pub fn parse_ssh_config_str(content: &str, target: &str) -> SshConfigMatch {
    let mut out = SshConfigMatch::default();
    let mut in_match = false;
    let mut active_block_matches = true;

    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_whitespace() || c == '=');
        let key = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let val = parts
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('=')
            .trim();

        if key == "host" {
            in_match = false;
            let patterns: Vec<&str> = val.split_whitespace().collect();
            let mut negated = false;
            let mut positive = false;
            for pat in patterns {
                if let Some(neg) = pat.strip_prefix('!') {
                    if ssh_host_pattern_matches(neg, target) {
                        negated = true;
                    }
                } else if ssh_host_pattern_matches(pat, target) {
                    positive = true;
                }
            }
            active_block_matches = positive && !negated;
            continue;
        }
        if key == "match" {
            in_match = true;
            active_block_matches = false;
            continue;
        }
        if in_match || !active_block_matches || val.is_empty() {
            continue;
        }

        match key.as_str() {
            "hostname" => {
                if out.hostname.is_none() {
                    out.hostname = Some(val.trim_matches(['"', '\'']).to_string());
                }
            }
            "port" => {
                if out.port.is_none() {
                    out.port = val.parse::<u16>().ok().filter(|&p| p > 0);
                }
            }
            "user" => {
                if out.user.is_none() {
                    out.user = Some(val.trim_matches(['"', '\'']).to_string());
                }
            }
            "identityfile" => {
                if out.identity_file.is_none() {
                    out.identity_file = Some(expand_tilde(val));
                }
            }
            "proxyjump" => {
                if out.proxy_jump.is_none() && !val.eq_ignore_ascii_case("none") {
                    out.proxy_jump = Some(val.trim_matches(['"', '\'']).to_string());
                }
            }
            "proxycommand" if !val.eq_ignore_ascii_case("none") => {
                out.has_proxy_command = true;
            }
            _ => {}
        }
    }

    out
}

pub fn resolve_ssh_config(target: &str) -> SshConfigMatch {
    let Some(home) = user_home_dir() else {
        return SshConfigMatch::default();
    };
    let path = home.join(".ssh").join("config");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return SshConfigMatch::default();
    };
    parse_ssh_config_str(&raw, target)
}

struct HopExpandState {
    visited: HashSet<String>,
    hops: Vec<SshHop>,
}

fn expand_hop_with_config(
    spec: &str,
    default_user: &str,
    explicit_password: Option<String>,
    explicit_identity: Option<PathBuf>,
    depth: usize,
    state: &mut HopExpandState,
) -> std::result::Result<(), SshOpenError> {
    const DEFAULT_SSH_PORT: u16 = 22;
    if depth > 4 {
        return Err(SshOpenError::ConnectFailed(
            "cadeia ProxyJump excedeu 4 saltos (possível ciclo)".into(),
        ));
    }

    let (parsed_user, parsed_host, parsed_port) = parse_jump_host_target(spec);
    if parsed_host.is_empty() {
        return Err(SshOpenError::ConnectFailed(format!(
            "destino SSH vazio em '{spec}'"
        )));
    }
    let visit_key = format!(
        "{}:{}",
        parsed_host.to_ascii_lowercase(),
        parsed_port.unwrap_or(DEFAULT_SSH_PORT)
    );
    if !state.visited.insert(visit_key) {
        return Err(SshOpenError::ConnectFailed(format!(
            "ciclo detectado na cadeia ProxyJump em '{spec}'"
        )));
    }

    let cfg = resolve_ssh_config(&parsed_host);
    if cfg.has_proxy_command {
        return Err(SshOpenError::FallbackToOsSsh(format!(
            "ProxyCommand configurado para '{parsed_host}' em ~/.ssh/config"
        )));
    }

    if let Some(ref pj) = cfg.proxy_jump {
        for token in pj.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            expand_hop_with_config(token, default_user, None, None, depth + 1, state)?;
        }
    }

    let eff_host = cfg.hostname.unwrap_or(parsed_host);
    let eff_port = parsed_port.or(cfg.port).unwrap_or(DEFAULT_SSH_PORT).max(1);
    let eff_user = parsed_user
        .or(cfg.user)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_user.to_string());
    let eff_key = explicit_identity.or(cfg.identity_file);

    state.hops.push(SshHop {
        host: eff_host,
        port: eff_port,
        user: eff_user,
        password: explicit_password,
        identity_file: eff_key,
    });
    Ok(())
}

/// Builds the ordered hop list `[jump_1, ..., jump_n, target]` (or just `[jump_1, ...]` when
/// `target` is `None`).
pub fn build_hop_chain(
    jump_spec: Option<&str>,
    jump_password: Option<String>,
    default_jump_user: &str,
    default_jump_identity: Option<&str>,
    target: Option<SshHop>,
) -> std::result::Result<Vec<SshHop>, SshOpenError> {
    let mut state = HopExpandState {
        visited: HashSet::new(),
        hops: Vec::new(),
    };

    if let Some(spec) = jump_spec.map(str::trim).filter(|s| !s.is_empty()) {
        let parts: Vec<&str> = spec
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        for (idx, part) in parts.iter().enumerate() {
            let pw = if idx == 0 {
                jump_password.clone()
            } else {
                None
            };
            let id = if idx == 0 {
                default_jump_identity
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(expand_tilde)
            } else {
                None
            };
            expand_hop_with_config(part, default_jump_user, pw, id, 0, &mut state)?;
        }
    }

    if let Some(t) = target {
        let cfg = resolve_ssh_config(&t.host);
        if cfg.has_proxy_command {
            return Err(SshOpenError::FallbackToOsSsh(format!(
                "ProxyCommand configurado para '{}' em ~/.ssh/config",
                t.host
            )));
        }
        if jump_spec.is_none_or(|s| s.trim().is_empty()) {
            if let Some(ref pj) = cfg.proxy_jump {
                for part in pj.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    expand_hop_with_config(
                        part,
                        &t.user,
                        jump_password.clone(),
                        None,
                        0,
                        &mut state,
                    )?;
                }
            }
        }
        let eff_host = cfg.hostname.unwrap_or(t.host);
        let eff_port = if t.port == 0 {
            cfg.port.unwrap_or(22)
        } else {
            t.port
        };
        let eff_user = if t.user.trim().is_empty() {
            cfg.user.unwrap_or_default()
        } else {
            t.user
        };
        let eff_key = t.identity_file.or(cfg.identity_file);
        state.hops.push(SshHop {
            host: eff_host,
            port: eff_port,
            user: eff_user,
            password: t.password,
            identity_file: eff_key,
        });
    }

    Ok(state.hops)
}

fn format_socket_addr(host: &str, port: u16) -> String {
    let h = host.trim();
    if h.contains(':') && !h.starts_with('[') {
        format!("[{h}]:{port}")
    } else {
        format!("{h}:{port}")
    }
}

fn classify_russh_connect_err(host: &str, err: &russh::Error) -> SshOpenError {
    let msg = format!("{err}");
    let low = msg.to_ascii_lowercase();
    if low.contains("kex")
        || low.contains("algorithm")
        || low.contains("cipher")
        || low.contains("signature")
        || low.contains("key exchange")
    {
        return SshOpenError::FallbackToOsSsh(format!("SSH {host}: algoritmo legado ({msg})"));
    }
    SshOpenError::ConnectFailed(format!("SSH {host}: {msg}"))
}

fn load_hop_keys(
    explicit_path: Option<&Path>,
) -> std::result::Result<Vec<keys::PrivateKey>, SshOpenError> {
    if let Some(path) = explicit_path {
        match keys::load_secret_key(path, None) {
            Ok(k) => return Ok(vec![k]),
            Err(keys::Error::KeyIsEncrypted) => {
                return Err(SshOpenError::FallbackToOsSsh(format!(
                    "chave SSH `{}` criptografada requer ssh-agent/passphrase",
                    path.display()
                )));
            }
            Err(e) => {
                return Err(SshOpenError::FallbackToOsSsh(format!(
                    "falha ao ler chave `{}`: {e}",
                    path.display()
                )));
            }
        }
    }

    let mut found = Vec::new();
    if let Some(home) = user_home_dir() {
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            let p = home.join(".ssh").join(name);
            if p.is_file() {
                if let Ok(k) = keys::load_secret_key(&p, None) {
                    found.push(k);
                }
            }
        }
    }
    Ok(found)
}

async fn authenticate_hop(
    handle: &mut Handle<ZerithSshHandler>,
    hop: &SshHop,
    deadline: Instant,
) -> std::result::Result<(), SshOpenError> {
    if hop.user.trim().is_empty() {
        return Err(SshOpenError::AuthFailed(format!(
            "usuário SSH vazio para `{}:{}`",
            hop.host, hop.port
        )));
    }

    let candidate_keys = if hop.identity_file.is_some() || hop.password.is_none() {
        load_hop_keys(hop.identity_file.as_deref())?
    } else {
        load_hop_keys(None).unwrap_or_default()
    };

    // 1. Public-key authentication
    for key in candidate_keys {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(SshOpenError::ConnectFailed(format!(
                "timeout autenticando chave SSH em {}:{}",
                hop.host, hop.port
            )));
        }
        let hash_alg = if key.algorithm().is_rsa() {
            timeout(Duration::from_millis(900), handle.best_supported_rsa_hash())
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten()
                .flatten()
        } else {
            None
        };
        let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
        match timeout(rem, handle.authenticate_publickey(&hop.user, key_with_alg)).await {
            Ok(Ok(AuthResult::Success)) => return Ok(()),
            Ok(Ok(AuthResult::Failure { .. })) => continue,
            Ok(Err(e)) => return Err(classify_russh_connect_err(&hop.host, &e)),
            Err(_) => {
                return Err(SshOpenError::ConnectFailed(format!(
                    "timeout autenticando SSH em {}:{}",
                    hop.host, hop.port
                )));
            }
        }
    }

    // 2. Password + keyboard-interactive authentication
    if let Some(ref pw) = hop.password {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(SshOpenError::ConnectFailed(format!(
                "timeout autenticando senha em {}:{}",
                hop.host, hop.port
            )));
        }
        match timeout(rem, handle.authenticate_password(&hop.user, pw.as_str())).await {
            Ok(Ok(AuthResult::Success)) => return Ok(()),
            Ok(Ok(AuthResult::Failure { .. })) => {}
            Ok(Err(e)) => return Err(classify_russh_connect_err(&hop.host, &e)),
            Err(_) => {
                return Err(SshOpenError::ConnectFailed(format!(
                    "timeout enviando senha SSH para {}:{}",
                    hop.host, hop.port
                )));
            }
        }

        // Fallback to keyboard-interactive (used by MikroTik / Cisco PAM / OpenSSH)
        let rem = deadline.saturating_duration_since(Instant::now());
        if !rem.is_zero() {
            let mut kbd = timeout(
                rem,
                handle.authenticate_keyboard_interactive_start(&hop.user, None),
            )
            .await
            .map_err(|_| {
                SshOpenError::ConnectFailed(format!(
                    "timeout keyboard-interactive SSH em {}:{}",
                    hop.host, hop.port
                ))
            })?
            .map_err(|e| classify_russh_connect_err(&hop.host, &e))?;

            for _ in 0..4 {
                match kbd {
                    KeyboardInteractiveAuthResponse::Success => return Ok(()),
                    KeyboardInteractiveAuthResponse::Failure { .. } => break,
                    KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        let answers = vec![pw.clone(); prompts.len()];
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        kbd = timeout(
                            rem,
                            handle.authenticate_keyboard_interactive_respond(answers),
                        )
                        .await
                        .map_err(|_| {
                            SshOpenError::ConnectFailed(format!(
                                "timeout respondendo prompt SSH em {}:{}",
                                hop.host, hop.port
                            ))
                        })?
                        .map_err(|e| classify_russh_connect_err(&hop.host, &e))?;
                    }
                }
            }
        }
    }

    if hop.password.is_none() && hop.identity_file.is_none() {
        return Err(SshOpenError::FallbackToOsSsh(format!(
            "sem senha/chave em memória para `{}@{}:{}` (tentar ssh/agent do sistema)",
            hop.user, hop.host, hop.port
        )));
    }

    Err(SshOpenError::AuthFailed(format!(
        "autenticação SSH recusada em `{}@{}:{}`",
        hop.user, hop.host, hop.port
    )))
}

async fn connect_hop_chain(
    hops: &[SshHop],
    connect_timeout: Duration,
) -> std::result::Result<(Vec<Handle<ZerithSshHandler>>, Option<String>), SshOpenError> {
    if hops.is_empty() {
        return Err(SshOpenError::ConnectFailed(
            "nenhum hop SSH informado".into(),
        ));
    }

    let deadline = Instant::now() + connect_timeout;
    let mut cfg = Config {
        inactivity_timeout: Some(Duration::from_secs(600)),
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    };
    cfg.preferred.kex = russh::Preferred::DEFAULT.kex;
    let config = Arc::new(cfg);

    let mut handles: Vec<Handle<ZerithSshHandler>> = Vec::with_capacity(hops.len());
    let banner_slot = Arc::new(TokioMutex::new(None));

    for (idx, hop) in hops.iter().enumerate() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(SshOpenError::ConnectFailed(format!(
                "timeout conectando hop SSH {}:{}",
                hop.host, hop.port
            )));
        }

        let handler = ZerithSshHandler {
            banner: Arc::clone(&banner_slot),
        };

        let mut handle = if idx == 0 {
            let addr = format_socket_addr(&hop.host, hop.port);
            let tcp = timeout(rem, TcpStream::connect(&addr))
                .await
                .map_err(|_| {
                    SshOpenError::ConnectFailed(format!(
                        "{}:{} inacessível (timeout TCP)",
                        hop.host, hop.port
                    ))
                })?
                .map_err(|e| {
                    SshOpenError::ConnectFailed(format!(
                        "{}:{} inacessível ({e})",
                        hop.host, hop.port
                    ))
                })?;
            let rem = deadline.saturating_duration_since(Instant::now());
            timeout(
                rem,
                client::connect_stream(Arc::clone(&config), tcp, handler),
            )
            .await
            .map_err(|_| {
                SshOpenError::ConnectFailed(format!(
                    "timeout handshake SSH em {}:{}",
                    hop.host, hop.port
                ))
            })?
            .map_err(|e| classify_russh_connect_err(&hop.host, &e))?
        } else {
            let prev = handles.last().expect("previous SSH hop handle");
            let chan = timeout(
                rem,
                prev.channel_open_direct_tcpip(&hop.host, u32::from(hop.port), "127.0.0.1", 0),
            )
            .await
            .map_err(|_| {
                SshOpenError::ConnectFailed(format!(
                    "timeout abrindo direct-tcpip para {}:{}",
                    hop.host, hop.port
                ))
            })?
            .map_err(|e| {
                SshOpenError::ConnectFailed(format!(
                    "falha direct-tcpip para {}:{} ({e})",
                    hop.host, hop.port
                ))
            })?;
            let stream = chan.into_stream();
            let rem = deadline.saturating_duration_since(Instant::now());
            timeout(
                rem,
                client::connect_stream(Arc::clone(&config), stream, handler),
            )
            .await
            .map_err(|_| {
                SshOpenError::ConnectFailed(format!(
                    "timeout handshake SSH via salto em {}:{}",
                    hop.host, hop.port
                ))
            })?
            .map_err(|e| classify_russh_connect_err(&hop.host, &e))?
        };

        authenticate_hop(&mut handle, hop, deadline).await?;
        handles.push(handle);
    }

    let banner = banner_slot.lock().await.take();
    Ok((handles, banner))
}

const SSH_POOL_IDLE_TTL: Duration = Duration::from_secs(90);
const SSH_POOL_MAX_ENTRIES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PoolHopKey {
    host: String,
    port: u16,
    user: String,
    identity: Option<String>,
    pw_digest: Option<u64>,
}

type PoolKey = Vec<PoolHopKey>;

struct PooledChain {
    handles: Arc<Vec<Handle<ZerithSshHandler>>>,
    banner: Option<String>,
    last_used: Instant,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn make_pool_key(hops: &[SshHop]) -> PoolKey {
    hops.iter()
        .map(|h| PoolHopKey {
            host: h.host.trim().to_ascii_lowercase(),
            port: h.port,
            user: h.user.trim().to_string(),
            identity: h
                .identity_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            pw_digest: h.password.as_deref().map(|p| fnv1a_64(p.as_bytes())),
        })
        .collect()
}

fn ssh_pool() -> &'static StdMutex<HashMap<PoolKey, PooledChain>> {
    static POOL: OnceLock<StdMutex<HashMap<PoolKey, PooledChain>>> = OnceLock::new();
    POOL.get_or_init(StdMutex::default)
}

fn prune_ssh_pool(map: &mut HashMap<PoolKey, PooledChain>, now: Instant) {
    map.retain(|_, entry| {
        now.saturating_duration_since(entry.last_used) < SSH_POOL_IDLE_TTL
            && !entry.handles.iter().any(Handle::is_closed)
    });
}

async fn acquire_pooled_hop_chain(
    hops: &[SshHop],
    connect_timeout: Duration,
) -> std::result::Result<(Chain, Option<String>, bool), SshOpenError> {
    let key = make_pool_key(hops);
    let now = Instant::now();
    {
        let mut guard = ssh_pool().lock().unwrap_or_else(|e| e.into_inner());
        prune_ssh_pool(&mut guard, now);
        if let Some(entry) = guard.get_mut(&key) {
            entry.last_used = now;
            return Ok((Arc::clone(&entry.handles), entry.banner.clone(), true));
        }
    }

    let (handles, banner) = connect_hop_chain(hops, connect_timeout).await?;
    let handles_arc = Arc::new(handles);
    let now_after = Instant::now();
    {
        let mut guard = ssh_pool().lock().unwrap_or_else(|e| e.into_inner());
        prune_ssh_pool(&mut guard, now_after);
        while guard.len() >= SSH_POOL_MAX_ENTRIES {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            } else {
                break;
            }
        }
        guard.insert(
            key,
            PooledChain {
                handles: Arc::clone(&handles_arc),
                banner: banner.clone(),
                last_used: now_after,
            },
        );
    }
    Ok((handles_arc, banner, false))
}

fn evict_pooled_hop_chain(hops: &[SshHop]) {
    let key = make_pool_key(hops);
    let mut guard = ssh_pool().lock().unwrap_or_else(|e| e.into_inner());
    guard.remove(&key);
}

pub fn ssh_pool_size() -> usize {
    let now = Instant::now();
    let mut guard = ssh_pool().lock().unwrap_or_else(|e| e.into_inner());
    prune_ssh_pool(&mut guard, now);
    guard.len()
}

pub fn clear_ssh_pool() {
    let mut guard = ssh_pool().lock().unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

fn clean_probe_banner_local(bytes: &[u8]) -> Option<String> {
    let raw = String::from_utf8_lossy(bytes);
    let cleaned: String = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(120).collect())
    }
}

/// Probes TCP reachability of `target_host:target_port` natively over an SSH jump-host chain
/// using `direct-tcpip` (no `ssh.exe` subprocess and no `SSH_ASKPASS` helper files).
pub fn probe_tcp_via_ssh_jump(
    jump_spec: &str,
    jump_password: Option<String>,
    default_jump_user: &str,
    default_jump_identity: Option<&str>,
    target_host: &str,
    target_port: u16,
    connect_timeout: Duration,
) -> JumpProbeOutcome {
    let hops = match build_hop_chain(
        Some(jump_spec),
        jump_password,
        default_jump_user,
        default_jump_identity,
        None,
    ) {
        Ok(h) if !h.is_empty() => h,
        Ok(_) => {
            return JumpProbeOutcome::FallbackToOsSsh {
                reason: "nenhum hop de salto configurado".into(),
            }
        }
        Err(SshOpenError::FallbackToOsSsh(reason)) => {
            return JumpProbeOutcome::FallbackToOsSsh { reason };
        }
        Err(e) => {
            return JumpProbeOutcome::Unreachable {
                detail: e.to_string(),
            }
        }
    };

    let last_jump_host = hops.last().map(|h| h.host.clone()).unwrap_or_default();
    let last_jump_port = hops.last().map_or(22, |h| h.port);
    let target = target_host.trim().to_string();
    let eff_port = if target_port == 0 { 22 } else { target_port };

    ssh_rt().block_on(async move {
        let t0 = Instant::now();
        let (mut handles, _, mut reused) =
            match acquire_pooled_hop_chain(&hops, connect_timeout).await {
                Ok(v) => v,
                Err(SshOpenError::FallbackToOsSsh(reason)) => {
                    return JumpProbeOutcome::FallbackToOsSsh { reason };
                }
                Err(SshOpenError::AuthFailed(detail)) => {
                    return JumpProbeOutcome::AuthBlocked {
                        jump_host: last_jump_host,
                        jump_port: last_jump_port,
                        detail,
                    };
                }
                Err(SshOpenError::ConnectFailed(detail)) => {
                    return JumpProbeOutcome::Unreachable { detail };
                }
            };

        let channel = loop {
            let Some(jump_handle) = handles.last() else {
                return JumpProbeOutcome::Unreachable {
                    detail: "sem sessão de salto ativa".into(),
                };
            };

            let open_res = timeout(
                Duration::from_millis(2500),
                jump_handle.channel_open_direct_tcpip(&target, u32::from(eff_port), "127.0.0.1", 0),
            )
            .await;

            match open_res {
                Ok(Ok(ch)) => break ch,
                Ok(Err(_)) | Err(_) if reused => {
                    evict_pooled_hop_chain(&hops);
                    reused = false;
                    match acquire_pooled_hop_chain(&hops, connect_timeout).await {
                        Ok((h, _, _)) => {
                            handles = h;
                            continue;
                        }
                        Err(SshOpenError::FallbackToOsSsh(reason)) => {
                            return JumpProbeOutcome::FallbackToOsSsh { reason };
                        }
                        Err(SshOpenError::AuthFailed(detail)) => {
                            return JumpProbeOutcome::AuthBlocked {
                                jump_host: last_jump_host,
                                jump_port: last_jump_port,
                                detail,
                            };
                        }
                        Err(SshOpenError::ConnectFailed(detail)) => {
                            return JumpProbeOutcome::Unreachable { detail };
                        }
                    }
                }
                Ok(Err(e)) => {
                    return JumpProbeOutcome::Unreachable {
                        detail: format!(
                            "via jump {last_jump_host}: {target}:{eff_port} inacessível ({e})"
                        ),
                    };
                }
                Err(_) => {
                    return JumpProbeOutcome::Unreachable {
                        detail: format!(
                            "via jump {last_jump_host}: timeout TCP até {target}:{eff_port}"
                        ),
                    };
                }
            }
        };

        let mut stream = channel.into_stream();
        let mut buf = [0u8; 160];
        let banner = match timeout(Duration::from_millis(900), stream.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => clean_probe_banner_local(&buf[..n]),
            _ => None,
        };
        let rtt_ms = t0.elapsed().as_millis() as u64;
        let _ = stream.shutdown().await;

        JumpProbeOutcome::Reachable { rtt_ms, banner }
    })
}

/// Opens an interactive PTY SSH shell over zero or more jump hops using `russh`.
pub fn open_interactive_shell(
    jump_spec: Option<&str>,
    jump_password: Option<String>,
    default_jump_user: &str,
    target: SshHop,
    connect_timeout: Duration,
) -> std::result::Result<NativeSshStream, SshOpenError> {
    let default_jump_id = target
        .identity_file
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let hops = build_hop_chain(
        jump_spec,
        jump_password,
        default_jump_user,
        default_jump_id.as_deref(),
        Some(target),
    )?;

    ssh_rt().block_on(async move {
        let (mut handles, mut auth_banner, mut reused) =
            acquire_pooled_hop_chain(&hops, connect_timeout).await?;
        let mut channel = loop {
            let target_handle = handles
                .last()
                .ok_or_else(|| SshOpenError::ConnectFailed("nenhuma sessão SSH aberta".into()))?;
            match timeout(Duration::from_secs(5), target_handle.channel_open_session()).await {
                Ok(Ok(ch)) => break ch,
                Ok(Err(_)) | Err(_) if reused => {
                    evict_pooled_hop_chain(&hops);
                    reused = false;
                    let (h, b, _) = acquire_pooled_hop_chain(&hops, connect_timeout).await?;
                    handles = h;
                    auth_banner = b;
                }
                Ok(Err(e)) => {
                    return Err(SshOpenError::ConnectFailed(format!(
                        "falha abrindo canal SSH: {e}"
                    )));
                }
                Err(_) => {
                    return Err(SshOpenError::ConnectFailed(
                        "timeout abrindo canal SSH".into(),
                    ));
                }
            }
        };

        timeout(
            Duration::from_secs(5),
            channel.request_pty(true, "xterm-256color", 200, 50, 0, 0, &[]),
        )
        .await
        .map_err(|_| SshOpenError::ConnectFailed("timeout requisitando PTY SSH".into()))?
        .map_err(|e| SshOpenError::ConnectFailed(format!("falha requisitando PTY SSH: {e}")))?;

        timeout(Duration::from_secs(5), channel.request_shell(true))
            .await
            .map_err(|_| SshOpenError::ConnectFailed("timeout abrindo shell SSH".into()))?
            .map_err(|e| SshOpenError::ConnectFailed(format!("falha abrindo shell SSH: {e}")))?;

        let (read_tx, read_rx) = std_mpsc::channel::<Vec<u8>>();
        let (write_tx, mut write_rx) = tokio_mpsc::unbounded_channel::<Vec<u8>>();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let alive = Arc::new(AtomicBool::new(true));
        let exit_code = Arc::new(AtomicI32::new(-1));

        let alive_pump = Arc::clone(&alive);
        let exit_pump = Arc::clone(&exit_code);
        tokio::spawn(async move {
            let _keep_handles_alive = handles;
            loop {
                tokio::select! {
                    msg = channel.wait() => {
                        match msg {
                            Some(ChannelMsg::Data { data }) => {
                                if !data.is_empty() && read_tx.send(data.to_vec()).is_err() {
                                    break;
                                }
                            }
                            Some(ChannelMsg::ExtendedData { data, .. }) => {
                                if !data.is_empty() && read_tx.send(data.to_vec()).is_err() {
                                    break;
                                }
                            }
                            Some(ChannelMsg::ExitStatus { exit_status }) => {
                                exit_pump.store(exit_status as i32, Ordering::SeqCst);
                            }
                            Some(ChannelMsg::Eof | ChannelMsg::Close) | None => break,
                            _ => {}
                        }
                    }
                    Some(out_bytes) = write_rx.recv() => {
                        if channel.data_bytes(out_bytes).await.is_err() {
                            break;
                        }
                    }
                    _ = &mut shutdown_rx => {
                        let _ = channel.eof().await;
                        let _ = channel.close().await;
                        break;
                    }
                }
            }
            alive_pump.store(false, Ordering::SeqCst);
            drop(read_tx);
        });

        Ok(NativeSshStream {
            reader: Box::new(NativeSshReader {
                rx: read_rx,
                pending: Vec::new(),
                offset: 0,
            }),
            writer: Box::new(NativeSshWriter { tx: write_tx }),
            alive,
            exit_code,
            shutdown: shutdown_tx,
            banner_note: auth_banner,
        })
    })
}

/// The connections of a hop chain; dropping the last holder closes them.
type Chain = Arc<Vec<Handle<ZerithSshHandler>>>;

/// A session channel at the end of `hops`, on the pooled connection when it
/// still answers. The caller holds the chain while it uses the channel.
async fn open_session(
    hops: &[SshHop],
    connect_timeout: Duration,
) -> std::result::Result<(Chain, russh::Channel<client::Msg>), SshOpenError> {
    let (mut handles, _, mut reused) = acquire_pooled_hop_chain(hops, connect_timeout).await?;
    loop {
        let target_handle = handles
            .last()
            .ok_or_else(|| SshOpenError::ConnectFailed("nenhuma sessão SSH aberta".into()))?;
        match timeout(
            Duration::from_secs(10),
            target_handle.channel_open_session(),
        )
        .await
        {
            Ok(Ok(ch)) => return Ok((handles, ch)),
            Ok(Err(_)) | Err(_) if reused => {
                evict_pooled_hop_chain(hops);
                reused = false;
                let (h, _, _) = acquire_pooled_hop_chain(hops, connect_timeout).await?;
                handles = h;
            }
            Ok(Err(e)) => {
                return Err(SshOpenError::ConnectFailed(format!(
                    "falha abrindo canal SSH: {e}"
                )));
            }
            Err(_) => {
                return Err(SshOpenError::ConnectFailed(
                    "timeout abrindo canal SSH".into(),
                ));
            }
        }
    }
}

/// Everything needed to reach a device over SSH.
#[derive(Clone)]
pub struct SshTarget {
    pub jump_host: Option<String>,
    pub jump_password: Option<String>,
    pub hop: SshHop,
}

pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit: Option<u32>,
}

/// Runs `command` with no terminal, `stdin` as its input, and returns its raw
/// output: how whole archives travel both ways in one stream.
pub fn exec_stream(
    target: &SshTarget,
    command: &str,
    stdin: Vec<u8>,
    max_stdout: usize,
    limit: Duration,
    cancel: &Cancel,
) -> std::result::Result<ExecOutput, SshOpenError> {
    let failed = |e: String| SshOpenError::ConnectFailed(e);
    let id = target
        .hop
        .identity_file
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let hops = build_hop_chain(
        target.jump_host.as_deref(),
        target.jump_password.clone(),
        &target.hop.user,
        id.as_deref(),
        Some(target.hop.clone()),
    )?;
    let deadline = Instant::now() + limit;
    ssh_rt().block_on(async move {
        let (_chain, channel) = open_session(&hops, Duration::from_secs(30)).await?;
        channel
            .exec(true, command)
            .await
            .map_err(|e| failed(format!("exec: {e}")))?;
        let (mut rx, tx) = channel.split();
        // Both ways at once: a server that answers before reading it all
        // would otherwise block on a full window.
        let writer = tokio::spawn(async move {
            // A command that ends early closes its input; its exit says why.
            let _ = tx.data(stdin.as_slice()).await;
            let _ = tx.eof().await;
            tx
        });
        let (mut stdout, mut stderr, mut exit) = (Vec::new(), Vec::new(), None);
        let end = loop {
            if cancel.is_cancelled() {
                break Err(failed("cancelado pelo usuário".into()));
            }
            if Instant::now() >= deadline {
                break Err(failed(format!("sem resposta em {}s", limit.as_secs())));
            }
            match timeout(Duration::from_millis(200), rx.wait()).await {
                Err(_) => {}
                Ok(None) => break Ok(()),
                Ok(Some(ChannelMsg::Data { data })) => {
                    if stdout.len() + data.len() > max_stdout {
                        break Err(failed("resposta grande demais".into()));
                    }
                    stdout.extend_from_slice(&data);
                }
                Ok(Some(ChannelMsg::ExtendedData { data, .. })) => {
                    if stderr.len() < 16 * 1024 {
                        stderr.extend_from_slice(&data);
                    }
                }
                Ok(Some(ChannelMsg::ExitStatus { exit_status })) => exit = Some(exit_status),
                Ok(Some(ChannelMsg::Failure)) => {
                    break Err(failed("o servidor recusou executar comandos (exec)".into()));
                }
                Ok(Some(_)) => {}
            }
        };
        if end.is_err() {
            writer.abort();
        } else if let Ok(tx) = writer.await {
            let _ = tx.close().await;
        }
        end.map(|()| ExecOutput {
            stdout,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            exit,
        })
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SftpTransferReport {
    pub bytes: u64,
    pub elapsed_ms: u128,
    pub hops: usize,
}

fn sftp_remote_needs_scp_fallback(remote_path: &str) -> bool {
    let trimmed = remote_path.trim();
    trimmed.is_empty()
        || trimmed.starts_with('~')
        || trimmed.contains('*')
        || trimmed.contains('?')
        || trimmed.contains('[')
}

/// Transfers a single file over native SSH SFTP (`russh-sftp`) across zero or
/// more jump hops. Returns [`SshOpenError::FallbackToOsSsh`] when the remote
/// device does not expose the SFTP subsystem, when wildcards/tilde/directories
/// require OS `scp`, or when credentials belong to the OS `ssh` agent.
#[allow(clippy::too_many_arguments)]
pub fn sftp_transfer(
    jump_spec: Option<&str>,
    jump_password: Option<String>,
    default_jump_user: &str,
    target: SshHop,
    local_path: &Path,
    remote_path: &str,
    is_download: bool,
    connect_timeout: Duration,
    cancel: &Cancel,
) -> std::result::Result<SftpTransferReport, SshOpenError> {
    if cancel.is_cancelled() {
        return Err(SshOpenError::ConnectFailed("cancelado pelo usuário".into()));
    }
    if sftp_remote_needs_scp_fallback(remote_path) {
        return Err(SshOpenError::FallbackToOsSsh(
            "caminho remoto com curinga ou ~ usa scp".into(),
        ));
    }
    if !is_download && local_path.is_dir() {
        return Err(SshOpenError::FallbackToOsSsh(
            "envio de diretório usa scp -r".into(),
        ));
    }

    let default_jump_id = target
        .identity_file
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let hops = build_hop_chain(
        jump_spec,
        jump_password,
        default_jump_user,
        default_jump_id.as_deref(),
        Some(target),
    )?;
    let hop_count = hops.len();
    let local_buf = local_path.to_path_buf();
    let remote = remote_path.trim().to_string();
    let started = Instant::now();

    ssh_rt().block_on(async move {
        let (handles, channel) = open_session(&hops, connect_timeout).await?;

        match timeout(
            Duration::from_secs(10),
            channel.request_subsystem(true, "sftp"),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                return Err(SshOpenError::FallbackToOsSsh(format!(
                    "subsistema SFTP recusado ({e})"
                )));
            }
            Err(_) => {
                return Err(SshOpenError::FallbackToOsSsh(
                    "timeout negociando subsistema SFTP".into(),
                ));
            }
        }
        let sftp = timeout(
            Duration::from_secs(10),
            russh_sftp::client::SftpSession::new(channel.into_stream()),
        )
        .await
        .map_err(|_| SshOpenError::FallbackToOsSsh("timeout no handshake SFTP".into()))?
        .map_err(|e| {
            SshOpenError::FallbackToOsSsh(format!("subsistema SFTP indisponível ({e})"))
        })?;
        sftp.set_timeout(30);

        let mut total_bytes: u64 = 0;
        let mut buf = vec![0u8; 64 * 1024];

        if is_download {
            if let Ok(meta) = sftp.metadata(&remote).await {
                if meta.is_dir() {
                    let _ = sftp.close().await;
                    return Err(SshOpenError::FallbackToOsSsh(
                        "download de diretório usa scp -r".into(),
                    ));
                }
            }
            let mut rfile = sftp
                .open(&remote)
                .await
                .map_err(|e| SshOpenError::ConnectFailed(format!("SFTP open `{remote}`: {e}")))?;
            let mut lfile = tokio::fs::File::create(&local_buf).await.map_err(|e| {
                SshOpenError::ConnectFailed(format!("falha criando `{}`: {e}", local_buf.display()))
            })?;
            loop {
                if cancel.is_cancelled() {
                    return Err(SshOpenError::ConnectFailed("cancelado pelo usuário".into()));
                }
                let n = rfile
                    .read(&mut buf)
                    .await
                    .map_err(|e| SshOpenError::ConnectFailed(format!("SFTP read: {e}")))?;
                if n == 0 {
                    break;
                }
                lfile
                    .write_all(&buf[..n])
                    .await
                    .map_err(|e| SshOpenError::ConnectFailed(format!("write local: {e}")))?;
                total_bytes += n as u64;
            }
            lfile
                .flush()
                .await
                .map_err(|e| SshOpenError::ConnectFailed(format!("flush local: {e}")))?;
            let _ = rfile.close().await;
        } else {
            let mut lfile = tokio::fs::File::open(&local_buf).await.map_err(|e| {
                SshOpenError::ConnectFailed(format!("falha abrindo `{}`: {e}", local_buf.display()))
            })?;
            let mut rfile = sftp
                .create(&remote)
                .await
                .map_err(|e| SshOpenError::ConnectFailed(format!("SFTP create `{remote}`: {e}")))?;
            loop {
                if cancel.is_cancelled() {
                    return Err(SshOpenError::ConnectFailed("cancelado pelo usuário".into()));
                }
                let n = lfile
                    .read(&mut buf)
                    .await
                    .map_err(|e| SshOpenError::ConnectFailed(format!("read local: {e}")))?;
                if n == 0 {
                    break;
                }
                rfile
                    .write_all(&buf[..n])
                    .await
                    .map_err(|e| SshOpenError::ConnectFailed(format!("SFTP write: {e}")))?;
                total_bytes += n as u64;
            }
            rfile
                .close()
                .await
                .map_err(|e| SshOpenError::ConnectFailed(format!("SFTP close: {e}")))?;
        }

        let _ = sftp.close().await;
        drop(handles);

        Ok(SftpTransferReport {
            bytes: total_bytes,
            elapsed_ms: started.elapsed().as_millis(),
            hops: hop_count,
        })
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTunnelInfo {
    pub id: String,
    pub local_addr: String,
    pub remote_host: String,
    pub remote_port: u16,
    pub target: String,
    pub active_connections: usize,
}

struct ActiveTunnel {
    target: String,
    local_addr: String,
    remote_host: String,
    remote_port: u16,
    active_conns: Arc<AtomicUsize>,
    shutdown: Option<oneshot::Sender<()>>,
}

static NEXT_TUNNEL_ID: AtomicUsize = AtomicUsize::new(1);

fn tunnel_registry() -> &'static StdMutex<HashMap<String, ActiveTunnel>> {
    static REG: OnceLock<StdMutex<HashMap<String, ActiveTunnel>>> = OnceLock::new();
    REG.get_or_init(StdMutex::default)
}

struct ConnGuard(Arc<AtomicUsize>);
impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Opens a persistent local TCP port forward (`127.0.0.1:<local_port>` ->
/// `<remote_host>:<remote_port>`) over an authenticated `russh` session (with
/// 0 or more jump hops).
#[allow(clippy::too_many_arguments)]
pub fn open_local_port_forward(
    jump_spec: Option<&str>,
    jump_password: Option<String>,
    default_jump_user: &str,
    target: SshHop,
    remote_host: &str,
    remote_port: u16,
    local_port: u16,
    connect_timeout: Duration,
) -> std::result::Result<LocalTunnelInfo, SshOpenError> {
    if remote_host.trim().is_empty() || remote_port == 0 {
        return Err(SshOpenError::ConnectFailed(
            "remote_host e remote_port são obrigatórios para net_tunnel".into(),
        ));
    }
    let target_label = format!("{}@{}:{}", target.user, target.host, target.port);
    let default_jump_id = target
        .identity_file
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let hops = build_hop_chain(
        jump_spec,
        jump_password,
        default_jump_user,
        default_jump_id.as_deref(),
        Some(target),
    )?;
    let r_host = remote_host.trim().to_string();

    ssh_rt().block_on(async move {
        let (handles_arc, _, _) = acquire_pooled_hop_chain(&hops, connect_timeout).await?;
        let listener = TcpListener::bind(("127.0.0.1", local_port))
            .await
            .map_err(|e| {
                SshOpenError::ConnectFailed(format!(
                    "falha ao abrir porta local 127.0.0.1:{local_port}: {e}"
                ))
            })?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| SshOpenError::ConnectFailed(format!("local_addr: {e}")))?
            .to_string();

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let active_conns = Arc::new(AtomicUsize::new(0));
        let active_clone = Arc::clone(&active_conns);
        let r_host_loop = r_host.clone();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = listener.accept() => {
                        let Ok((mut client_tcp, peer)) = res else {
                            break;
                        };
                        let handles_conn = Arc::clone(&handles_arc);
                        let rh = r_host_loop.clone();
                        let active = Arc::clone(&active_clone);
                        tokio::spawn(async move {
                            active.fetch_add(1, Ordering::SeqCst);
                            let _guard = ConnGuard(active);
                            let Some(h) = handles_conn.last() else {
                                return;
                            };
                            let peer_ip = peer.ip().to_string();
                            let Ok(Ok(chan)) = timeout(
                                Duration::from_secs(10),
                                h.channel_open_direct_tcpip(
                                    &rh,
                                    u32::from(remote_port),
                                    &peer_ip,
                                    u32::from(peer.port()),
                                ),
                            )
                            .await
                            else {
                                return;
                            };
                            let mut remote_stream = chan.into_stream();
                            let _ = tokio::io::copy_bidirectional(&mut client_tcp, &mut remote_stream).await;
                            let _ = remote_stream.shutdown().await;
                        });
                    }
                    _ = &mut shutdown_rx => {
                        break;
                    }
                }
            }
            drop(handles_arc);
        });

        let id = format!("tun-{}", NEXT_TUNNEL_ID.fetch_add(1, Ordering::Relaxed));
        let info = LocalTunnelInfo {
            id: id.clone(),
            local_addr: local_addr.clone(),
            remote_host: r_host.clone(),
            remote_port,
            target: target_label.clone(),
            active_connections: 0,
        };
        let mut reg = tunnel_registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.insert(
            id,
            ActiveTunnel {
                target: target_label,
                local_addr,
                remote_host: r_host,
                remote_port,
                active_conns,
                shutdown: Some(shutdown_tx),
            },
        );
        Ok(info)
    })
}

pub fn list_local_tunnels() -> Vec<LocalTunnelInfo> {
    let reg = tunnel_registry().lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<LocalTunnelInfo> = reg
        .iter()
        .map(|(id, t)| LocalTunnelInfo {
            id: id.clone(),
            local_addr: t.local_addr.clone(),
            remote_host: t.remote_host.clone(),
            remote_port: t.remote_port,
            target: t.target.clone(),
            active_connections: t.active_conns.load(Ordering::SeqCst),
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn close_local_tunnel(id: &str) -> std::result::Result<(), String> {
    let key = id.trim();
    let mut reg = tunnel_registry().lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut entry) = reg.remove(key) else {
        return Err(format!("túnel `{key}` não encontrado"));
    };
    if let Some(tx) = entry.shutdown.take() {
        let _ = tx.send(());
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    #[test]
    fn ssh_config_parser_handles_aliases_wildcards_proxyjump_and_proxycommand() {
        let cfg = r#"
# Comentário inicial
Host alfa-borda-jump
    HostName 198.51.100.10
    Port 9090
    User jump-zerith
    IdentityFile ~/.ssh/id_rsa_alfa_jump
    ServerAliveInterval 30

Host legacy-proxy
    HostName 10.1.1.1
    ProxyCommand ssh -W %h:%p bastion

Host hop-chain
    HostName 10.20.30.40
    ProxyJump alfa-borda-jump

Host *
    User fallback-user
    Port 2222
"#;

        let alfa = parse_ssh_config_str(cfg, "alfa-borda-jump");
        assert_eq!(alfa.hostname.as_deref(), Some("198.51.100.10"));
        assert_eq!(alfa.port, Some(9090));
        assert_eq!(alfa.user.as_deref(), Some("jump-zerith"));
        assert!(alfa
            .identity_file
            .as_ref()
            .is_some_and(|p| p.ends_with("id_rsa_alfa_jump")));
        assert!(!alfa.has_proxy_command);

        let proxied = parse_ssh_config_str(cfg, "legacy-proxy");
        assert!(proxied.has_proxy_command);

        let chained = parse_ssh_config_str(cfg, "hop-chain");
        assert_eq!(chained.proxy_jump.as_deref(), Some("alfa-borda-jump"));
        assert_eq!(chained.user.as_deref(), Some("fallback-user"));
        assert_eq!(chained.port, Some(2222));
    }

    #[derive(Default)]
    struct MockSftpState {
        files: HashMap<String, Vec<u8>>,
        handles: HashMap<russh_sftp::protocol::SftpHandle, (String, Vec<u8>)>,
        next_handle: u64,
    }

    #[derive(Clone, Default)]
    struct MockSftpServer {
        state: Arc<TokioMutex<MockSftpState>>,
    }

    impl russh_sftp::server::Handler for MockSftpServer {
        type Error = russh_sftp::protocol::StatusCode;

        fn unimplemented(&self) -> Self::Error {
            russh_sftp::protocol::StatusCode::OpUnsupported
        }

        async fn open(
            &mut self,
            id: u32,
            filename: String,
            pflags: russh_sftp::protocol::OpenFlags,
            _attrs: russh_sftp::protocol::FileAttributes,
        ) -> std::result::Result<russh_sftp::protocol::Handle, Self::Error> {
            let mut st = self.state.lock().await;
            let data = if pflags.contains(russh_sftp::protocol::OpenFlags::TRUNCATE) {
                st.files.insert(filename.clone(), Vec::new());
                Vec::new()
            } else if let Some(existing) = st.files.get(&filename) {
                existing.clone()
            } else if pflags.contains(russh_sftp::protocol::OpenFlags::CREATE) {
                st.files.insert(filename.clone(), Vec::new());
                Vec::new()
            } else {
                return Err(russh_sftp::protocol::StatusCode::NoSuchFile);
            };
            st.next_handle += 1;
            let h = russh_sftp::protocol::SftpHandle::from(format!("h{}", st.next_handle));
            st.handles.insert(h.clone(), (filename, data));
            Ok(russh_sftp::protocol::Handle { id, handle: h })
        }

        async fn write(
            &mut self,
            id: u32,
            handle: russh_sftp::protocol::SftpHandle,
            offset: u64,
            data: Vec<u8>,
        ) -> std::result::Result<russh_sftp::protocol::Status, Self::Error> {
            let mut st = self.state.lock().await;
            let Some((fname, buf)) = st.handles.get_mut(&handle) else {
                return Err(russh_sftp::protocol::StatusCode::Failure);
            };
            let end = offset as usize + data.len();
            if buf.len() < end {
                buf.resize(end, 0);
            }
            buf[offset as usize..end].copy_from_slice(&data);
            let fname_owned = fname.clone();
            let snapshot = buf.clone();
            st.files.insert(fname_owned, snapshot);
            Ok(russh_sftp::protocol::Status {
                id,
                status_code: russh_sftp::protocol::StatusCode::Ok,
                error_message: "Ok".into(),
                language_tag: "en-US".into(),
            })
        }

        async fn read(
            &mut self,
            id: u32,
            handle: russh_sftp::protocol::SftpHandle,
            offset: u64,
            len: u32,
        ) -> std::result::Result<russh_sftp::protocol::Data, Self::Error> {
            let st = self.state.lock().await;
            let Some((_, buf)) = st.handles.get(&handle) else {
                return Err(russh_sftp::protocol::StatusCode::Failure);
            };
            let off = offset as usize;
            if off >= buf.len() {
                return Err(russh_sftp::protocol::StatusCode::Eof);
            }
            let end = (off + len as usize).min(buf.len());
            Ok(russh_sftp::protocol::Data {
                id,
                data: buf[off..end].to_vec(),
            })
        }

        async fn close(
            &mut self,
            id: u32,
            handle: russh_sftp::protocol::SftpHandle,
        ) -> std::result::Result<russh_sftp::protocol::Status, Self::Error> {
            let mut st = self.state.lock().await;
            st.handles.remove(&handle);
            Ok(russh_sftp::protocol::Status {
                id,
                status_code: russh_sftp::protocol::StatusCode::Ok,
                error_message: "Ok".into(),
                language_tag: "en-US".into(),
            })
        }

        async fn stat(
            &mut self,
            id: u32,
            path: String,
        ) -> std::result::Result<russh_sftp::protocol::Attrs, Self::Error> {
            let st = self.state.lock().await;
            let Some(buf) = st.files.get(&path) else {
                return Err(russh_sftp::protocol::StatusCode::NoSuchFile);
            };
            let mut attrs = russh_sftp::protocol::FileAttributes::empty();
            attrs.size = Some(buf.len() as u64);
            Ok(russh_sftp::protocol::Attrs { id, attrs })
        }
    }

    /// Commands waiting for the end of their input.
    type Execs = Arc<TokioMutex<HashMap<russh::ChannelId, (String, Vec<u8>)>>>;

    #[derive(Clone)]
    struct MockSshServer {
        expected_user: String,
        expected_password: String,
        prompt: String,
        forward_targets: Arc<TokioMutex<HashMap<String, String>>>,
        shell_channels: Arc<TokioMutex<HashSet<russh::ChannelId>>>,
        session_channels:
            Arc<TokioMutex<HashMap<russh::ChannelId, russh::Channel<russh::server::Msg>>>>,
        sftp_state: Arc<TokioMutex<MockSftpState>>,
        execs: Execs,
        /// `HOME` of the commands it runs.
        home: PathBuf,
    }

    impl russh::server::Handler for MockSshServer {
        type Error = russh::Error;

        async fn auth_password(
            &mut self,
            user: &str,
            password: &str,
        ) -> std::result::Result<russh::server::Auth, Self::Error> {
            if user == self.expected_user && password == self.expected_password {
                Ok(russh::server::Auth::Accept)
            } else {
                Ok(russh::server::Auth::reject())
            }
        }

        async fn channel_open_session(
            &mut self,
            channel: russh::Channel<russh::server::Msg>,
            reply: russh::server::ChannelOpenHandle,
            _session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            self.session_channels
                .lock()
                .await
                .insert(channel.id(), channel);
            reply.accept().await;
            Ok(())
        }

        async fn pty_request(
            &mut self,
            channel: russh::ChannelId,
            _term: &str,
            _col_width: u32,
            _row_height: u32,
            _pix_width: u32,
            _pix_height: u32,
            _modes: &[(russh::Pty, u32)],
            session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            self.shell_channels.lock().await.insert(channel);
            let _ = session.channel_success(channel);
            Ok(())
        }

        async fn shell_request(
            &mut self,
            channel: russh::ChannelId,
            session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            self.shell_channels.lock().await.insert(channel);
            let _ = session.channel_success(channel);
            let _ = session.data(channel, format!("\r\n{}", self.prompt));
            Ok(())
        }

        async fn exec_request(
            &mut self,
            channel: russh::ChannelId,
            data: &[u8],
            session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            let cmd = String::from_utf8_lossy(data).into_owned();
            self.execs.lock().await.insert(channel, (cmd, Vec::new()));
            session.channel_success(channel)
        }

        /// The whole input is in: runs the command on this computer's `sh`.
        async fn channel_eof(
            &mut self,
            channel: russh::ChannelId,
            session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            let Some((cmd, input)) = self.execs.lock().await.remove(&channel) else {
                return Ok(());
            };
            let home = self.home.clone();
            let handle = session.handle();
            tokio::spawn(async move {
                let out = tokio::task::spawn_blocking(move || {
                    let mut child = std::process::Command::new("sh")
                        .args(["-c", &cmd])
                        .env("HOME", home)
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()
                        .unwrap();
                    let mut stdin = child.stdin.take().unwrap();
                    let feed = std::thread::spawn(move || {
                        let _ = stdin.write_all(&input);
                    });
                    let out = child.wait_with_output().unwrap();
                    feed.join().unwrap();
                    out
                })
                .await
                .unwrap();
                let _ = handle.data(channel, out.stdout).await;
                let _ = handle.extended_data(channel, 1, out.stderr).await;
                let code = out.status.code().unwrap_or(255) as u32;
                let _ = handle.exit_status_request(channel, code).await;
                let _ = handle.eof(channel).await;
                let _ = handle.close(channel).await;
            });
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            channel: russh::ChannelId,
            name: &str,
            session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            if name == "sftp" {
                self.shell_channels.lock().await.remove(&channel);
                if let Some(ch) = self.session_channels.lock().await.remove(&channel) {
                    let _ = session.channel_success(channel);
                    let srv = MockSftpServer {
                        state: Arc::clone(&self.sftp_state),
                    };
                    tokio::spawn(async move {
                        russh_sftp::server::run(ch.into_stream(), srv).await;
                    });
                    return Ok(());
                }
            }
            let _ = session.channel_failure(channel);
            Ok(())
        }

        async fn data(
            &mut self,
            channel: russh::ChannelId,
            data: &[u8],
            session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            if let Some((_, input)) = self.execs.lock().await.get_mut(&channel) {
                input.extend_from_slice(data);
                return Ok(());
            }
            if !self.shell_channels.lock().await.contains(&channel) {
                return Ok(());
            }
            let cmd = String::from_utf8_lossy(data).trim().to_string();
            if !cmd.is_empty() {
                let reply_txt = format!("{cmd}\r\nOK:{cmd}\r\n{}", self.prompt);
                let _ = session.data(channel, reply_txt);
            }
            Ok(())
        }

        async fn channel_open_direct_tcpip(
            &mut self,
            channel: russh::Channel<russh::server::Msg>,
            host_to_connect: &str,
            port_to_connect: u32,
            _originator_address: &str,
            _originator_port: u32,
            reply: russh::server::ChannelOpenHandle,
            _session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            let map = self.forward_targets.lock().await;
            let key = format!("{host_to_connect}:{port_to_connect}");
            let real_addr = map.get(&key).cloned().unwrap_or_else(|| key.clone());
            drop(map);

            match TcpStream::connect(&real_addr).await {
                Ok(mut remote) => {
                    reply.accept().await;
                    let mut tunnel = channel.into_stream();
                    tokio::spawn(async move {
                        let _ = tokio::io::copy_bidirectional(&mut tunnel, &mut remote).await;
                    });
                }
                Err(_) => {
                    reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                }
            }
            Ok(())
        }
    }

    async fn spawn_mock_ssh(handler: MockSshServer) -> u16 {
        let mut cfg = russh::server::Config {
            auth_rejection_time: Duration::from_millis(10),
            inactivity_timeout: Some(Duration::from_secs(30)),
            ..Default::default()
        };
        let key = russh::keys::ssh_key::PrivateKey::random(
            &mut russh::keys::key::safe_rng(),
            russh::keys::Algorithm::Ed25519,
        )
        .unwrap();
        cfg.keys.push(key);
        let cfg = Arc::new(cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let c = Arc::clone(&cfg);
                let h = handler.clone();
                tokio::spawn(async move {
                    let _ = russh::server::run_stream(c, stream, h).await;
                });
            }
        });
        port
    }

    fn read_until_contains(reader: &mut dyn Read, needle: &str, budget: Duration) -> String {
        let start = Instant::now();
        let mut acc = Vec::new();
        let mut buf = [0u8; 1024];
        while start.elapsed() < budget {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    acc.extend_from_slice(&buf[..n]);
                    let s = String::from_utf8_lossy(&acc);
                    if s.contains(needle) {
                        return s.into_owned();
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&acc).into_owned()
    }

    #[test]
    fn loopback_direct_ssh_password_and_interactive_shell() {
        let port = ssh_rt().block_on(async {
            spawn_mock_ssh(MockSshServer {
                expected_user: "noc".into(),
                expected_password: "secret-123".into(),
                prompt: "R1# ".into(),
                forward_targets: Arc::default(),
                shell_channels: Arc::default(),
                session_channels: Arc::default(),
                sftp_state: Arc::default(),
                execs: Arc::default(),
                home: PathBuf::new(),
            })
            .await
        });

        let mut stream = open_interactive_shell(
            None,
            None,
            "noc",
            SshHop {
                host: "127.0.0.1".into(),
                port,
                user: "noc".into(),
                password: Some("secret-123".into()),
                identity_file: None,
            },
            Duration::from_secs(5),
        )
        .unwrap();

        let banner = read_until_contains(&mut *stream.reader, "R1#", Duration::from_secs(3));
        assert!(banner.contains("R1#"), "banner was: {banner}");

        stream.writer.write_all(b"show version\n").unwrap();
        stream.writer.flush().unwrap();
        let reply = read_until_contains(
            &mut *stream.reader,
            "OK:show version",
            Duration::from_secs(3),
        );
        assert!(reply.contains("OK:show version"), "reply was: {reply}");
        assert!(stream.alive.load(Ordering::SeqCst));
        let _ = stream.shutdown.send(());
    }

    #[test]
    fn loopback_two_hop_jump_probe_and_separate_passwords() {
        let (jump_port, target_port, tcp_banner_port) = ssh_rt().block_on(async {
            let t_port = spawn_mock_ssh(MockSshServer {
                expected_user: "router-admin".into(),
                expected_password: "target-secret-xyz".into(),
                prompt: "CONCENTRADOR> ".into(),
                forward_targets: Arc::default(),
                shell_channels: Arc::default(),
                session_channels: Arc::default(),
                sftp_state: Arc::default(),
                execs: Arc::default(),
                home: PathBuf::new(),
            })
            .await;

            // Plain TCP listener returning an SSH banner to test probe_tcp_via_ssh_jump banner read
            let banner_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let b_port = banner_listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = banner_listener.accept().await {
                    let _ = s.write_all(b"SSH-2.0-ROSSSH\r\n").await;
                    let _ = s.shutdown().await;
                }
            });

            let mut fwd = HashMap::new();
            fwd.insert("192.0.2.10:22".to_string(), format!("127.0.0.1:{t_port}"));
            fwd.insert("192.0.2.11:22".to_string(), format!("127.0.0.1:{b_port}"));

            let j_port = spawn_mock_ssh(MockSshServer {
                expected_user: "jump-user".into(),
                expected_password: "jump-secret-abc".into(),
                prompt: "JUMP$ ".into(),
                forward_targets: Arc::new(TokioMutex::new(fwd)),
                shell_channels: Arc::default(),
                session_channels: Arc::default(),
                sftp_state: Arc::default(),
                execs: Arc::default(),
                home: PathBuf::new(),
            })
            .await;

            (j_port, t_port, b_port)
        });
        let _ = (target_port, tcp_banner_port);

        let jump_spec = format!("jump-user@127.0.0.1:{jump_port}");
        let probe = probe_tcp_via_ssh_jump(
            &jump_spec,
            Some("jump-secret-abc".into()),
            "fallback",
            None,
            "192.0.2.11",
            22,
            Duration::from_secs(5),
        );
        match probe {
            JumpProbeOutcome::Reachable { banner, .. } => {
                assert!(
                    banner.as_deref().is_some_and(|b| b.contains("ROSSSH")),
                    "unexpected banner: {banner:?}"
                );
            }
            other => panic!("expected Reachable via jump, got: {other:?}"),
        }

        // Wrong jump password must report AuthBlocked
        let bad_probe = probe_tcp_via_ssh_jump(
            &jump_spec,
            Some("wrong-jump-pw".into()),
            "fallback",
            None,
            "192.0.2.11",
            22,
            Duration::from_secs(5),
        );
        assert!(
            matches!(bad_probe, JumpProbeOutcome::AuthBlocked { .. }),
            "expected AuthBlocked, got: {bad_probe:?}"
        );

        // Two-hop interactive shell with distinct jump password and target password
        let mut stream = open_interactive_shell(
            Some(&jump_spec),
            Some("jump-secret-abc".into()),
            "fallback",
            SshHop {
                host: "192.0.2.10".into(),
                port: 22,
                user: "router-admin".into(),
                password: Some("target-secret-xyz".into()),
                identity_file: None,
            },
            Duration::from_secs(5),
        )
        .unwrap();

        let prompt =
            read_until_contains(&mut *stream.reader, "CONCENTRADOR>", Duration::from_secs(3));
        assert!(prompt.contains("CONCENTRADOR>"), "prompt was: {prompt}");

        stream
            .writer
            .write_all(b"/system/identity/print\n")
            .unwrap();
        stream.writer.flush().unwrap();
        let reply = read_until_contains(
            &mut *stream.reader,
            "OK:/system/identity/print",
            Duration::from_secs(3),
        );
        assert!(
            reply.contains("OK:/system/identity/print"),
            "reply was: {reply}"
        );
        let _ = stream.shutdown.send(());
    }

    #[test]
    fn loopback_sftp_upload_and_download() {
        let port = ssh_rt().block_on(async {
            spawn_mock_ssh(MockSshServer {
                expected_user: "sftp-user".into(),
                expected_password: "sftp-pw".into(),
                prompt: "SFTP> ".into(),
                forward_targets: Arc::default(),
                shell_channels: Arc::default(),
                session_channels: Arc::default(),
                sftp_state: Arc::default(),
                execs: Arc::default(),
                home: PathBuf::new(),
            })
            .await
        });

        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("export.rsc");
        let dst_path = dir.path().join("downloaded.rsc");
        let payload = b"/interface bridge add name=br-lan\n/ip address add address=10.0.0.1/24 interface=br-lan\n";
        std::fs::write(&src_path, payload).unwrap();

        let target = || SshHop {
            host: "127.0.0.1".into(),
            port,
            user: "sftp-user".into(),
            password: Some("sftp-pw".into()),
            identity_file: None,
        };
        let cancel = Cancel::default();
        let up = sftp_transfer(
            None,
            None,
            "sftp-user",
            target(),
            &src_path,
            "/flash/export.rsc",
            false,
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap();
        assert_eq!(up.bytes, payload.len() as u64);

        let down = sftp_transfer(
            None,
            None,
            "sftp-user",
            target(),
            &dst_path,
            "/flash/export.rsc",
            true,
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap();
        assert_eq!(down.bytes, payload.len() as u64);
        assert_eq!(std::fs::read(&dst_path).unwrap(), payload);
    }

    #[test]
    fn loopback_local_port_forward_and_close() {
        let ssh_port = ssh_rt().block_on(async {
            let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let echo_port = echo_listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((mut sock, _)) = echo_listener.accept().await {
                    tokio::spawn(async move {
                        let (mut r, mut w) = sock.split();
                        let _ = tokio::io::copy(&mut r, &mut w).await;
                    });
                }
            });

            let mut fwd = HashMap::new();
            fwd.insert("192.168.88.1:8080".into(), format!("127.0.0.1:{echo_port}"));
            spawn_mock_ssh(MockSshServer {
                expected_user: "tun-user".into(),
                expected_password: "tun-pw".into(),
                prompt: "GW> ".into(),
                forward_targets: Arc::new(TokioMutex::new(fwd)),
                shell_channels: Arc::default(),
                session_channels: Arc::default(),
                sftp_state: Arc::default(),
                execs: Arc::default(),
                home: PathBuf::new(),
            })
            .await
        });

        let info = open_local_port_forward(
            None,
            None,
            "tun-user",
            SshHop {
                host: "127.0.0.1".into(),
                port: ssh_port,
                user: "tun-user".into(),
                password: Some("tun-pw".into()),
                identity_file: None,
            },
            "192.168.88.1",
            8080,
            0,
            Duration::from_secs(5),
        )
        .unwrap();

        assert!(list_local_tunnels().iter().any(|t| t.id == info.id));

        let mut tcp = std::net::TcpStream::connect(&info.local_addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        tcp.write_all(b"hello-direct-tcpip").unwrap();
        tcp.flush().unwrap();
        let mut buf = [0u8; 32];
        let n = tcp.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello-direct-tcpip");
        drop(tcp);

        close_local_tunnel(&info.id).unwrap();
        assert!(!list_local_tunnels().iter().any(|t| t.id == info.id));
    }

    #[test]
    fn loopback_ssh_pool_reuses_single_connection_across_probes_and_sftp() {
        let accepted = Arc::new(AtomicUsize::new(0));
        let (jump_port, _) = ssh_rt().block_on({
            let accepted = Arc::clone(&accepted);
            async move {
                let banner_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let b_port = banner_listener.local_addr().unwrap().port();
                tokio::spawn(async move {
                    while let Ok((mut s, _)) = banner_listener.accept().await {
                        let _ = s.write_all(b"SSH-2.0-POOLED\r\n").await;
                        let _ = s.shutdown().await;
                    }
                });

                let mut fwd = HashMap::new();
                fwd.insert("10.77.77.1:22".into(), format!("127.0.0.1:{b_port}"));

                let mut cfg = russh::server::Config {
                    auth_rejection_time: Duration::from_millis(10),
                    inactivity_timeout: Some(Duration::from_secs(30)),
                    ..Default::default()
                };
                let key = russh::keys::ssh_key::PrivateKey::random(
                    &mut russh::keys::key::safe_rng(),
                    russh::keys::Algorithm::Ed25519,
                )
                .unwrap();
                cfg.keys.push(key);
                let cfg = Arc::new(cfg);

                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let srv = MockSshServer {
                    expected_user: "pool-u".into(),
                    expected_password: "pool-pw".into(),
                    prompt: "POOL# ".into(),
                    forward_targets: Arc::new(TokioMutex::new(fwd)),
                    shell_channels: Arc::default(),
                    session_channels: Arc::default(),
                    sftp_state: Arc::default(),
                    execs: Arc::default(),
                    home: PathBuf::new(),
                };
                tokio::spawn(async move {
                    while let Ok((stream, _)) = listener.accept().await {
                        accepted.fetch_add(1, Ordering::SeqCst);
                        let c = Arc::clone(&cfg);
                        let h = srv.clone();
                        tokio::spawn(async move {
                            let _ = russh::server::run_stream(c, stream, h).await;
                        });
                    }
                });
                (port, b_port)
            }
        });

        let jump_spec = format!("pool-u@127.0.0.1:{jump_port}");
        for _ in 0..3 {
            match probe_tcp_via_ssh_jump(
                &jump_spec,
                Some("pool-pw".into()),
                "pool-u",
                None,
                "10.77.77.1",
                22,
                Duration::from_secs(5),
            ) {
                JumpProbeOutcome::Reachable { banner, .. } => {
                    assert!(banner.as_deref().is_some_and(|b| b.contains("POOLED")));
                }
                other => panic!("expected Reachable, got {other:?}"),
            }
        }
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            1,
            "3 probes over same jump must multiplex on 1 TCP/SSH connection"
        );
        assert!(ssh_pool_size() >= 1);

        // Two SFTP transfers on the same target reuse that pooled SSH session too.
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("cfg.txt");
        let dst = dir.path().join("cfg-copy.txt");
        std::fs::write(&src, b"hostname R1\n").unwrap();
        let target = || SshHop {
            host: "127.0.0.1".into(),
            port: jump_port,
            user: "pool-u".into(),
            password: Some("pool-pw".into()),
            identity_file: None,
        };
        let cancel = Cancel::default();
        sftp_transfer(
            None,
            None,
            "pool-u",
            target(),
            &src,
            "/tmp/cfg.txt",
            false,
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap();
        sftp_transfer(
            None,
            None,
            "pool-u",
            target(),
            &dst,
            "/tmp/cfg.txt",
            true,
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"hostname R1\n");
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            1,
            "probes + SFTP upload + SFTP download all multiplexed over 1 SSH connection"
        );
    }

    /// A server on this computer that runs commands with its `sh`.
    pub(in crate::network) fn exec_server(home: &Path) -> SshTarget {
        let port = ssh_rt().block_on(spawn_mock_ssh(MockSshServer {
            expected_user: "dev".into(),
            expected_password: "dev-pw".into(),
            prompt: "$ ".into(),
            forward_targets: Arc::default(),
            shell_channels: Arc::default(),
            session_channels: Arc::default(),
            sftp_state: Arc::default(),
            execs: Arc::default(),
            home: home.to_path_buf(),
        }));
        SshTarget {
            jump_host: None,
            jump_password: None,
            hop: SshHop {
                host: "127.0.0.1".into(),
                port,
                user: "dev".into(),
                password: Some("dev-pw".into()),
                identity_file: None,
            },
        }
    }
}
