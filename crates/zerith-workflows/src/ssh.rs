//! Nó `ssh_command`: destino (campos do nó + equipamento do inventário),
//! linha de comando do `ssh` e senha por `SSH_ASKPASS`.
//!
//! Senha: as ferramentas de rede (`zerith_tools::network::net_connect`) abrem
//! um terminal (ConPTY/`script`) e digitam a senha no prompt; o motor não pode
//! depender de `zerith-tools` (que depende dele) e roda sem terminal, então
//! usa o mecanismo padrão do OpenSSH para isso: um askpass que só ecoa uma
//! variável de ambiente do processo filho. Nada de `sshpass` nem crate nova;
//! a senha não passa pela linha de comando nem por arquivo.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::{Result, WorkflowError};

/// Destino já resolvido.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SshTarget {
    pub host: String,
    pub user: Option<String>,
    pub port: u16,
    pub identity_file: Option<String>,
    /// Nome do segredo com a senha; só vale sem `identity_file`.
    pub password_secret: Option<String>,
    pub jump_host: Option<String>,
    pub jump_password_secret: Option<String>,
    pub legacy: bool,
}

/// Campos do `<raiz>/inventory.toml` que o nó usa (o formato completo é o
/// `DeviceEntry` de `zerith_tools::network`; aqui só leitura).
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct InventoryDevice {
    name: String,
    client: Option<String>,
    host: String,
    port: Option<u16>,
    user: String,
    secret_ref: Option<String>,
    jump_host: Option<String>,
    legacy_ssh: bool,
}

/// Perfis padrão por cliente em `<raiz>/inventory.toml`.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct ClientProfile {
    name: String,
    user: Option<String>,
    secret_ref: Option<String>,
    jump_host: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct InventoryFile {
    clients: Vec<ClientProfile>,
    devices: Vec<InventoryDevice>,
}

fn cfg_str<'a>(cfg: &'a Value, key: &str) -> Option<&'a str> {
    cfg.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Equipamento `cliente/nome` (ou só `nome`) de `<raiz>/inventory.toml`, já aplicando
/// herança de usuário e segredo padrão do cliente quando omitidos no equipamento.
fn inventory_device(data_root: &Path, key: &str) -> Result<InventoryDevice> {
    let path = data_root.join("inventory.toml");
    let raw = std::fs::read_to_string(&path).map_err(|e| {
        WorkflowError::Exec(format!("device '{key}': sem {} ({e})", path.display()))
    })?;
    let inv: InventoryFile = toml::from_str(&raw)
        .map_err(|e| WorkflowError::Exec(format!("inventory.toml inválido: {e}")))?;
    let (client, name) = match key.rsplit_once('/') {
        Some((c, n)) => (Some(c.trim()), n.trim()),
        None => (None, key.trim()),
    };
    let mut dev = inv
        .devices
        .into_iter()
        .find(|d| {
            d.name.trim().eq_ignore_ascii_case(name)
                && client.is_none_or(|c| {
                    d.client
                        .as_deref()
                        .is_some_and(|dc| dc.trim().eq_ignore_ascii_case(c))
                })
        })
        .ok_or_else(|| WorkflowError::Exec(format!("device '{key}' não está no inventário")))?;

    if let Some(dev_client) = dev
        .client
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(prof) = inv
            .clients
            .iter()
            .find(|c| c.name.trim().eq_ignore_ascii_case(dev_client))
        {
            if dev.user.trim().is_empty() {
                if let Some(u) = prof
                    .user
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    dev.user = u.to_string();
                }
            }
            let client_secret = prof
                .secret_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(cs) = client_secret {
                let has_own_in_vault = dev
                    .secret_ref
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|r| zerith_core::secrets::get_secret(r).is_ok());
                if dev
                    .secret_ref
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
                    || !has_own_in_vault
                {
                    dev.secret_ref = Some(cs.to_string());
                }
            }
            if dev.jump_host.as_deref().is_none_or(|s| s.trim().is_empty()) {
                if let Some(jh) = prof
                    .jump_host
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    dev.jump_host = Some(jh.to_string());
                }
            }
        }
    }
    Ok(dev)
}

fn parse_jump_endpoint(raw: &str) -> (Option<String>, String, Option<u16>) {
    let trimmed = raw.trim();
    let (user, rest) = match trimmed.split_once('@') {
        Some((u, r)) if !u.trim().is_empty() => (Some(u.trim().to_string()), r.trim()),
        _ => (None, trimmed),
    };
    if let Some(after_open) = rest.strip_prefix('[') {
        if let Some((addr, tail)) = after_open.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.trim().parse::<u16>().ok());
            return (user, addr.trim().to_string(), port);
        }
    }
    if rest.matches(':').count() == 1 {
        if let Some((host, p)) = rest.split_once(':') {
            if let Ok(port) = p.trim().parse::<u16>() {
                return (user, host.trim().to_string(), Some(port));
            }
        }
    }
    (user, rest.to_string(), None)
}

fn find_jump_secret_in_inventory(
    data_root: &Path,
    jump_spec: &str,
    dev_client: Option<&str>,
) -> Option<String> {
    let last_hop = jump_spec.split(',').next_back()?.trim();
    let (_, j_host, _) = parse_jump_endpoint(last_hop);
    if j_host.is_empty() {
        return None;
    }
    let raw = std::fs::read_to_string(data_root.join("inventory.toml")).ok()?;
    let inv: InventoryFile = toml::from_str(&raw).ok()?;
    if let Some(dev) = inv
        .devices
        .iter()
        .filter(|d| {
            d.host.trim().eq_ignore_ascii_case(&j_host)
                || d.name.trim().eq_ignore_ascii_case(&j_host)
        })
        .max_by_key(|d| match (dev_client, d.client.as_deref()) {
            (Some(a), Some(b)) => a.trim().eq_ignore_ascii_case(b.trim()),
            _ => false,
        })
    {
        if let Some(sr) = dev
            .secret_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(sr.to_string());
        }
    }
    if let Some(c) = dev_client {
        if let Some(prof) = inv
            .clients
            .iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(c.trim()))
        {
            return prof
                .secret_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
    }
    None
}

/// Valor que entra na linha do `ssh`: sem `-` no início, espaço ou controle.
fn ssh_token(what: &str, v: &str) -> Result<String> {
    let v = v.trim();
    if v.is_empty() || v.starts_with('-') || v.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(WorkflowError::Exec(format!("{what} SSH inválido")));
    }
    Ok(v.to_string())
}

/// Junta `device` (inventário) com os campos do nó; o que o nó define vence.
pub(crate) fn target(cfg: &Value, data_root: &Path) -> Result<SshTarget> {
    let dev = cfg_str(cfg, "device")
        .map(|key| inventory_device(data_root, key))
        .transpose()?;
    let host = cfg_str(cfg, "host")
        .map(str::to_string)
        .or_else(|| dev.as_ref().map(|d| d.host.clone()))
        .filter(|h| !h.trim().is_empty())
        .ok_or_else(|| WorkflowError::Exec("host SSH obrigatório".into()))?;
    let user = cfg_str(cfg, "user")
        .map(str::to_string)
        .or_else(|| dev.as_ref().map(|d| d.user.clone()))
        .filter(|u| !u.trim().is_empty());
    let port = cfg
        .get("port")
        .and_then(Value::as_u64)
        .or_else(|| dev.as_ref().and_then(|d| d.port).map(u64::from))
        .unwrap_or(22)
        .clamp(1, 65535) as u16;
    let identity_file = cfg_str(cfg, "identity_file").map(str::to_string);
    let password_secret = match identity_file {
        Some(_) => None,
        None => cfg_str(cfg, "password_secret")
            .map(str::to_string)
            .or_else(|| dev.as_ref().and_then(|d| d.secret_ref.clone()))
            .filter(|s| !s.trim().is_empty()),
    };
    let jump_host = cfg_str(cfg, "jump_host")
        .map(str::to_string)
        .or_else(|| dev.as_ref().and_then(|d| d.jump_host.clone()))
        .filter(|s| !s.trim().is_empty())
        .map(|j| ssh_token("jump_host", &j))
        .transpose()?;
    let jump_password_secret = cfg_str(cfg, "jump_password_secret")
        .map(str::to_string)
        .or_else(|| {
            jump_host.as_deref().and_then(|j| {
                let c = dev.as_ref().and_then(|d| d.client.as_deref());
                find_jump_secret_in_inventory(data_root, j, c)
            })
        });
    let legacy = cfg
        .get("legacy_ssh")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| dev.as_ref().is_some_and(|d| d.legacy_ssh));
    Ok(SshTarget {
        host: ssh_token("host", &host)?,
        user: user.map(|u| ssh_token("usuário", &u)).transpose()?,
        port,
        identity_file,
        password_secret,
        jump_host,
        jump_password_secret,
        legacy,
    })
}

/// Argumentos do `ssh` (sem o binário). Com senha: só password/keyboard-
/// interactive, uma tentativa; sem senha: `BatchMode`. `legacy`: os mesmos
/// algoritmos antigos de `zerith_tools::network::build_ssh_command`.
pub(crate) fn args(t: &SshTarget, remote_cmd: &str) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-p".into(),
        t.port.to_string(),
    ];
    let opts: &[&str] = if t.password_secret.is_some() {
        &[
            "PreferredAuthentications=password,keyboard-interactive",
            "PubkeyAuthentication=no",
            "NumberOfPasswordPrompts=1",
        ]
    } else {
        &["BatchMode=yes"]
    };
    for o in opts {
        a.extend(["-o".into(), (*o).into()]);
    }
    if let Some(k) = &t.identity_file {
        a.extend(["-i".into(), k.clone()]);
    }
    if t.legacy {
        for o in [
            "KexAlgorithms=+diffie-hellman-group14-sha1,diffie-hellman-group1-sha1",
            "HostKeyAlgorithms=+ssh-rsa",
            "PubkeyAcceptedAlgorithms=+ssh-rsa",
        ] {
            a.extend(["-o".into(), o.into()]);
        }
    }
    if let Some(j) = &t.jump_host {
        a.extend(["-J".into(), j.clone()]);
    }
    a.push(match &t.user {
        Some(u) => format!("{u}@{}", t.host),
        None => t.host.clone(),
    });
    a.push(remote_cmd.to_string());
    a
}

/// Variável que leva a senha ao askpass (só no ambiente do `ssh` filho).
pub(crate) const ASKPASS_ENV: &str = "ZERITH_SSH_PASSWORD";

/// Script de askpass temporário que só imprime [`ASKPASS_ENV`]. Apagado no
/// `Drop`.
/// ponytail: `SSH_ASKPASS_REQUIRE=force` é do OpenSSH >= 8.4 (Debian 11+,
/// Ubuntu 22.04+); mais antigo cai no `DISPLAY` sem terminal. No Windows vai um
/// `.cmd` — validado só no Linux, onde o daemon roda.
pub(crate) struct AskPass(pub PathBuf);

impl AskPass {
    pub(crate) fn create() -> Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let (ext, body) = if cfg!(windows) {
            (
                "cmd",
                format!("@echo off\r\nsetlocal EnableDelayedExpansion\r\necho(!{ASKPASS_ENV}!\r\n"),
            )
        } else {
            (
                "sh",
                format!("#!/bin/sh\nprintf '%s\\n' \"${ASKPASS_ENV}\"\n"),
            )
        };
        let path =
            std::env::temp_dir().join(format!("zerith-askpass-{}-{n}.{ext}", std::process::id()));
        std::fs::write(&path, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self(path))
    }

    /// Ambiente do `ssh` filho: askpass forçado e a senha.
    pub(crate) fn env<'a>(&'a self, password: &'a str) -> Vec<(&'a str, String)> {
        let mut env = vec![
            ("SSH_ASKPASS", self.0.to_string_lossy().into_owned()),
            ("SSH_ASKPASS_REQUIRE", "force".to_string()),
            (ASKPASS_ENV, password.to_string()),
        ];
        if std::env::var_os("DISPLAY").is_none() {
            env.push(("DISPLAY", ":0".to_string()));
        }
        env
    }
}

impl Drop for AskPass {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NativeExecError {
    FallbackToOsSsh(String),
    Failed(String),
}

struct WfSshHop {
    host: String,
    port: u16,
    user: String,
    password: Option<String>,
    identity_file: Option<PathBuf>,
}

struct WfSshHandler;

impl russh::client::Handler for WfSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        Ok(true)
    }
}

fn wf_ssh_rt() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("zerith-wf-ssh")
            .enable_all()
            .build()
            .expect("zerith-wf-ssh tokio runtime")
    })
}

fn wf_user_home() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

fn format_sock(host: &str, port: u16) -> String {
    let h = host.trim();
    if h.contains(':') && !h.starts_with('[') {
        format!("[{h}]:{port}")
    } else {
        format!("{h}:{port}")
    }
}

fn classify_russh_err(host: &str, err: &russh::Error) -> NativeExecError {
    let msg = format!("{err}");
    let low = msg.to_ascii_lowercase();
    if low.contains("kex")
        || low.contains("algorithm")
        || low.contains("cipher")
        || low.contains("signature")
    {
        NativeExecError::FallbackToOsSsh(format!("SSH {host}: {msg}"))
    } else {
        NativeExecError::Failed(format!("SSH {host}: {msg}"))
    }
}

fn load_wf_keys(
    explicit: Option<&Path>,
) -> std::result::Result<Vec<russh::keys::PrivateKey>, NativeExecError> {
    if let Some(path) = explicit {
        match russh::keys::load_secret_key(path, None) {
            Ok(k) => return Ok(vec![k]),
            Err(e) => {
                return Err(NativeExecError::FallbackToOsSsh(format!(
                    "chave SSH `{}` ({e})",
                    path.display()
                )));
            }
        }
    }
    let mut keys = Vec::new();
    if let Some(home) = wf_user_home() {
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            let p = home.join(".ssh").join(name);
            if p.is_file() {
                if let Ok(k) = russh::keys::load_secret_key(&p, None) {
                    keys.push(k);
                }
            }
        }
    }
    Ok(keys)
}

async fn authenticate_wf_hop(
    handle: &mut russh::client::Handle<WfSshHandler>,
    hop: &WfSshHop,
    deadline: std::time::Instant,
) -> std::result::Result<(), NativeExecError> {
    use russh::client::{AuthResult, KeyboardInteractiveAuthResponse};
    use russh::keys::PrivateKeyWithHashAlg;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::time::timeout;

    if hop.user.trim().is_empty() {
        return Err(NativeExecError::Failed(format!(
            "usuário SSH vazio para {}:{}",
            hop.host, hop.port
        )));
    }

    let keys = if hop.identity_file.is_some() || hop.password.is_none() {
        load_wf_keys(hop.identity_file.as_deref())?
    } else {
        load_wf_keys(None).unwrap_or_default()
    };

    for key in keys {
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        if rem.is_zero() {
            return Err(NativeExecError::Failed(format!(
                "timeout autenticando SSH em {}:{}",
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
        let key_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
        match timeout(rem, handle.authenticate_publickey(&hop.user, key_alg)).await {
            Ok(Ok(AuthResult::Success)) => return Ok(()),
            Ok(Ok(AuthResult::Failure { .. })) => continue,
            Ok(Err(e)) => return Err(classify_russh_err(&hop.host, &e)),
            Err(_) => {
                return Err(NativeExecError::Failed(format!(
                    "timeout autenticando SSH em {}:{}",
                    hop.host, hop.port
                )));
            }
        }
    }

    if let Some(ref pw) = hop.password {
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        if rem.is_zero() {
            return Err(NativeExecError::Failed(format!(
                "timeout autenticando senha em {}:{}",
                hop.host, hop.port
            )));
        }
        match timeout(rem, handle.authenticate_password(&hop.user, pw.as_str())).await {
            Ok(Ok(AuthResult::Success)) => return Ok(()),
            Ok(Ok(AuthResult::Failure { .. })) => {}
            Ok(Err(e)) => return Err(classify_russh_err(&hop.host, &e)),
            Err(_) => {
                return Err(NativeExecError::Failed(format!(
                    "timeout enviando senha SSH para {}:{}",
                    hop.host, hop.port
                )));
            }
        }
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        if !rem.is_zero() {
            let mut kbd = timeout(
                rem,
                handle.authenticate_keyboard_interactive_start(&hop.user, None),
            )
            .await
            .map_err(|_| NativeExecError::Failed("timeout keyboard-interactive SSH".into()))?
            .map_err(|e| classify_russh_err(&hop.host, &e))?;

            for _ in 0..4 {
                match kbd {
                    KeyboardInteractiveAuthResponse::Success => return Ok(()),
                    KeyboardInteractiveAuthResponse::Failure { .. } => break,
                    KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        let answers = vec![pw.clone(); prompts.len()];
                        let rem = deadline.saturating_duration_since(std::time::Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        kbd = timeout(
                            rem,
                            handle.authenticate_keyboard_interactive_respond(answers),
                        )
                        .await
                        .map_err(|_| NativeExecError::Failed("timeout SSH prompt".into()))?
                        .map_err(|e| classify_russh_err(&hop.host, &e))?;
                    }
                }
            }
        }
    }

    if hop.password.is_none() && hop.identity_file.is_none() {
        return Err(NativeExecError::FallbackToOsSsh(format!(
            "sem senha em memória para `{}@{}:{}`",
            hop.user, hop.host, hop.port
        )));
    }
    Err(NativeExecError::Failed(format!(
        "autenticação SSH recusada em `{}@{}:{}`",
        hop.user, hop.host, hop.port
    )))
}

/// Executes `remote_cmd` over native `russh` (supporting multi-hop `jump_host`).
pub(crate) fn exec_native(
    t: &SshTarget,
    password: Option<&str>,
    jump_password: Option<&str>,
    remote_cmd: &str,
    exec_timeout: std::time::Duration,
) -> std::result::Result<String, NativeExecError> {
    use std::sync::Arc;
    use tokio::net::TcpStream;
    use tokio::time::timeout;

    if t.legacy {
        return Err(NativeExecError::FallbackToOsSsh(
            "legacy_ssh usa OpenSSH CLI".into(),
        ));
    }

    let default_user = t
        .user
        .clone()
        .filter(|u| !u.trim().is_empty())
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_else(|| "admin".into());

    let mut hops: Vec<WfSshHop> = Vec::new();
    if let Some(ref jump_raw) = t.jump_host {
        let parts: Vec<&str> = jump_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        for (idx, part) in parts.iter().enumerate() {
            let (ju, jh, jp) = parse_jump_endpoint(part);
            let is_last_jump = idx + 1 == parts.len();
            hops.push(WfSshHop {
                host: jh,
                port: jp.unwrap_or(22),
                user: ju.unwrap_or_else(|| default_user.clone()),
                password: if is_last_jump {
                    jump_password.map(str::to_string)
                } else {
                    None
                },
                identity_file: t.identity_file.as_deref().map(PathBuf::from),
            });
        }
    }
    hops.push(WfSshHop {
        host: t.host.clone(),
        port: if t.port == 0 { 22 } else { t.port },
        user: default_user,
        password: password.map(str::to_string),
        identity_file: t.identity_file.as_deref().map(PathBuf::from),
    });

    let cmd = remote_cmd.to_string();
    wf_ssh_rt().block_on(async move {
        let deadline = std::time::Instant::now() + exec_timeout;
        let mut cfg = russh::client::Config {
            nodelay: true,
            ..Default::default()
        };
        cfg.preferred.kex = russh::Preferred::DEFAULT.kex;
        let cfg = Arc::new(cfg);

        let mut handles: Vec<russh::client::Handle<WfSshHandler>> = Vec::with_capacity(hops.len());
        for (idx, hop) in hops.iter().enumerate() {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return Err(NativeExecError::Failed(format!(
                    "timeout conectando SSH em {}:{}",
                    hop.host, hop.port
                )));
            }
            let mut h = if idx == 0 {
                let addr = format_sock(&hop.host, hop.port);
                let tcp = timeout(rem, TcpStream::connect(&addr))
                    .await
                    .map_err(|_| {
                        NativeExecError::Failed(format!("{}:{} timeout TCP", hop.host, hop.port))
                    })?
                    .map_err(|e| {
                        NativeExecError::Failed(format!(
                            "{}:{} inacessível ({e})",
                            hop.host, hop.port
                        ))
                    })?;
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                timeout(
                    rem,
                    russh::client::connect_stream(Arc::clone(&cfg), tcp, WfSshHandler),
                )
                .await
                .map_err(|_| NativeExecError::Failed("timeout handshake SSH".into()))?
                .map_err(|e| classify_russh_err(&hop.host, &e))?
            } else {
                let prev = handles.last().expect("prev hop");
                let chan = timeout(
                    rem,
                    prev.channel_open_direct_tcpip(&hop.host, u32::from(hop.port), "127.0.0.1", 0),
                )
                .await
                .map_err(|_| NativeExecError::Failed("timeout direct-tcpip".into()))?
                .map_err(|e| NativeExecError::Failed(format!("direct-tcpip falhou: {e}")))?;
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                timeout(
                    rem,
                    russh::client::connect_stream(
                        Arc::clone(&cfg),
                        chan.into_stream(),
                        WfSshHandler,
                    ),
                )
                .await
                .map_err(|_| NativeExecError::Failed("timeout handshake SSH via salto".into()))?
                .map_err(|e| classify_russh_err(&hop.host, &e))?
            };
            authenticate_wf_hop(&mut h, hop, deadline).await?;
            handles.push(h);
        }

        let target_handle = handles
            .last()
            .ok_or_else(|| NativeExecError::Failed("sem sessão SSH".into()))?;
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        let mut channel = timeout(rem, target_handle.channel_open_session())
            .await
            .map_err(|_| NativeExecError::Failed("timeout abrindo canal exec".into()))?
            .map_err(|e| NativeExecError::Failed(format!("falha abrindo canal exec: {e}")))?;

        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        timeout(rem, channel.exec(true, cmd.as_bytes()))
            .await
            .map_err(|_| NativeExecError::Failed("timeout enviando comando SSH".into()))?
            .map_err(|e| NativeExecError::Failed(format!("falha executando comando SSH: {e}")))?;

        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let mut exit_status: Option<u32> = None;

        loop {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return Err(NativeExecError::Failed(format!(
                    "timeout aguardando saída SSH após {:?}",
                    exec_timeout
                )));
            }
            match timeout(rem, channel.wait()).await {
                Ok(Some(russh::ChannelMsg::Data { data })) => stdout_buf.extend_from_slice(&data),
                Ok(Some(russh::ChannelMsg::ExtendedData { data, ext })) => {
                    if ext == 1 {
                        stderr_buf.extend_from_slice(&data);
                    } else {
                        stdout_buf.extend_from_slice(&data);
                    }
                }
                Ok(Some(russh::ChannelMsg::ExitStatus { exit_status: st })) => {
                    exit_status = Some(st);
                }
                Ok(Some(russh::ChannelMsg::Eof | russh::ChannelMsg::Close)) | Ok(None) => break,
                Ok(Some(_)) => {}
                Err(_) => {
                    return Err(NativeExecError::Failed(format!(
                        "timeout aguardando fim do comando SSH após {:?}",
                        exec_timeout
                    )));
                }
            }
        }

        let mut out = String::from_utf8_lossy(&stdout_buf).into_owned();
        let err_txt = String::from_utf8_lossy(&stderr_buf);
        if !err_txt.trim().is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&err_txt);
        }
        if let Some(code) = exit_status.filter(|&c| c != 0) {
            return Err(NativeExecError::Failed(format!(
                "ssh exit {code}: {}",
                out.trim()
            )));
        }
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn linha_do_ssh_com_legacy_porta_e_senha() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(
            &json!({"host": "198.18.0.1", "user": "admin", "port": 2222,
                    "legacy_ssh": true, "password_secret": "dude-senha"}),
            dir.path(),
        )
        .unwrap();
        let a = args(&t, "/system identity print");
        let line = a.join(" ");
        assert!(line.contains("-p 2222"), "{line}");
        assert!(line.contains("HostKeyAlgorithms=+ssh-rsa"));
        assert!(line.contains("PubkeyAcceptedAlgorithms=+ssh-rsa"));
        assert!(line.contains("KexAlgorithms=+diffie-hellman-group14-sha1"));
        assert!(line.contains("PreferredAuthentications=password"));
        assert!(!line.contains("BatchMode"), "senha não usa BatchMode");
        assert_eq!(a[a.len() - 2], "admin@198.18.0.1");
        assert_eq!(a[a.len() - 1], "/system identity print");
        assert!(!line.contains("dude-senha"), "só o nome, nunca a senha");

        // Chave vence a senha; sem legacy não há algoritmos antigos.
        let t = target(
            &json!({"host": "h", "identity_file": "/k", "password_secret": "x"}),
            dir.path(),
        )
        .unwrap();
        let line = args(&t, "uptime").join(" ");
        assert!(line.contains("BatchMode=yes") && line.contains("-i /k"));
        assert!(line.contains("-p 22") && !line.contains("ssh-rsa"));
        assert_eq!(t.password_secret, None);

        assert!(target(&json!({"host": "-oProxyCommand=x"}), dir.path()).is_err());
        assert!(target(&json!({"host": "h", "user": "a b"}), dir.path()).is_err());
    }

    #[test]
    fn device_do_inventario_e_campos_do_no_vencem() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("inventory.toml"),
            r#"
[[devices]]
name = "dude"
client = "Exemplo"
host = "198.18.10.1"
port = 2200
user = "noc"
secret_ref = "net_exemplo_dude"
legacy_ssh = true

[[devices]]
name = "dude"
client = "Outro"
host = "198.18.20.1"
user = "x"
"#,
        )
        .unwrap();
        let t = target(&json!({"device": "exemplo/DUDE"}), dir.path()).unwrap();
        assert_eq!(
            t,
            SshTarget {
                host: "198.18.10.1".into(),
                user: Some("noc".into()),
                port: 2200,
                identity_file: None,
                password_secret: Some("net_exemplo_dude".into()),
                jump_host: None,
                jump_password_secret: None,
                legacy: true,
            }
        );
        let t = target(
            &json!({"device": "Outro/dude", "port": 22, "legacy_ssh": false}),
            dir.path(),
        )
        .unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.legacy),
            ("198.18.20.1", 22, false)
        );
        assert!(target(&json!({"device": "nada/x"}), dir.path()).is_err());
    }

    #[test]
    fn workflow_ssh_inherits_client_user_and_secret_ref() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("inventory.toml"),
            r#"
[[clients]]
name = "AcmeNet"
user = "noc"
secret_ref = "net_client_acmenet"

[[devices]]
name = "bng-01"
client = "AcmeNet"
host = "198.18.10.2"
"#,
        )
        .unwrap();
        let t = target(&json!({"device": "acmenet/bng-01"}), dir.path()).unwrap();
        assert_eq!(t.user.as_deref(), Some("noc"));
        assert_eq!(t.password_secret.as_deref(), Some("net_client_acmenet"));
    }

    #[test]
    fn workflow_ssh_inherits_jump_host_and_resolves_jump_secret() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("inventory.toml"),
            r#"
[[clients]]
name = "Amauri"
user = "noc"
jump_host = "jump-zerith@45.232.64.142:9090"

[[devices]]
name = "borda-jump"
client = "Amauri"
host = "45.232.64.142"
port = 9090
secret_ref = "amauri_borda_pw"

[[devices]]
name = "concentrador"
client = "Amauri"
host = "10.68.68.1"
secret_ref = "amauri_conc_pw"
"#,
        )
        .unwrap();
        let t = target(&json!({"device": "Amauri/concentrador"}), dir.path()).unwrap();
        assert_eq!(
            t.jump_host.as_deref(),
            Some("jump-zerith@45.232.64.142:9090")
        );
        assert_eq!(t.jump_password_secret.as_deref(), Some("amauri_borda_pw"));
        assert_eq!(t.password_secret.as_deref(), Some("amauri_conc_pw"));
    }

    #[test]
    fn workflow_exec_native_runs_direct_and_two_hop_jump_over_loopback() {
        use std::collections::HashMap;
        use std::sync::Arc;
        use tokio::net::{TcpListener, TcpStream};
        use tokio::sync::Mutex as TokioMutex;

        #[derive(Clone)]
        struct WfMockSsh {
            user: String,
            pw: String,
            tag: String,
            fwd: Arc<TokioMutex<HashMap<String, String>>>,
        }

        impl russh::server::Handler for WfMockSsh {
            type Error = russh::Error;

            async fn auth_password(
                &mut self,
                user: &str,
                password: &str,
            ) -> std::result::Result<russh::server::Auth, Self::Error> {
                if user == self.user && password == self.pw {
                    Ok(russh::server::Auth::Accept)
                } else {
                    Ok(russh::server::Auth::reject())
                }
            }

            async fn channel_open_session(
                &mut self,
                _ch: russh::Channel<russh::server::Msg>,
                reply: russh::server::ChannelOpenHandle,
                _session: &mut russh::server::Session,
            ) -> std::result::Result<(), Self::Error> {
                reply.accept().await;
                Ok(())
            }

            async fn exec_request(
                &mut self,
                channel: russh::ChannelId,
                data: &[u8],
                session: &mut russh::server::Session,
            ) -> std::result::Result<(), Self::Error> {
                let cmd = String::from_utf8_lossy(data);
                let _ = session.channel_success(channel);
                let _ = session.data(channel, format!("{}:{cmd}\n", self.tag));
                let _ = session.exit_status_request(channel, 0);
                let _ = session.eof(channel);
                let _ = session.close(channel);
                Ok(())
            }

            async fn channel_open_direct_tcpip(
                &mut self,
                channel: russh::Channel<russh::server::Msg>,
                host: &str,
                port: u32,
                _: &str,
                _: u32,
                reply: russh::server::ChannelOpenHandle,
                _: &mut russh::server::Session,
            ) -> std::result::Result<(), Self::Error> {
                let target_addr = self
                    .fwd
                    .lock()
                    .await
                    .get(&format!("{host}:{port}"))
                    .cloned()
                    .unwrap_or_else(|| format!("{host}:{port}"));
                match TcpStream::connect(&target_addr).await {
                    Ok(mut remote) => {
                        reply.accept().await;
                        let mut stream = channel.into_stream();
                        tokio::spawn(async move {
                            let _ = tokio::io::copy_bidirectional(&mut stream, &mut remote).await;
                        });
                    }
                    Err(_) => {
                        reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                    }
                }
                Ok(())
            }
        }

        async fn spawn_srv(srv: WfMockSsh) -> u16 {
            let mut cfg = russh::server::Config {
                auth_rejection_time: std::time::Duration::from_millis(10),
                inactivity_timeout: Some(std::time::Duration::from_secs(30)),
                ..Default::default()
            };
            cfg.keys.push(
                russh::keys::ssh_key::PrivateKey::random(
                    &mut russh::keys::key::safe_rng(),
                    russh::keys::Algorithm::Ed25519,
                )
                .unwrap(),
            );
            let cfg = Arc::new(cfg);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let c = Arc::clone(&cfg);
                    let h = srv.clone();
                    tokio::spawn(async move {
                        let _ = russh::server::run_stream(c, stream, h).await;
                    });
                }
            });
            port
        }

        let (jump_port, target_port) = wf_ssh_rt().block_on(async {
            let t_port = spawn_srv(WfMockSsh {
                user: "target-u".into(),
                pw: "target-pw".into(),
                tag: "TARGET".into(),
                fwd: Arc::default(),
            })
            .await;
            let mut map = HashMap::new();
            map.insert("10.50.0.1:22".into(), format!("127.0.0.1:{t_port}"));
            let j_port = spawn_srv(WfMockSsh {
                user: "jump-u".into(),
                pw: "jump-pw".into(),
                tag: "JUMP".into(),
                fwd: Arc::new(TokioMutex::new(map)),
            })
            .await;
            (j_port, t_port)
        });

        let direct = exec_native(
            &SshTarget {
                host: "127.0.0.1".into(),
                user: Some("target-u".into()),
                port: target_port,
                ..Default::default()
            },
            Some("target-pw"),
            None,
            "show bgp summary",
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        assert!(direct.contains("TARGET:show bgp summary"), "{direct}");

        let via_jump = exec_native(
            &SshTarget {
                host: "10.50.0.1".into(),
                user: Some("target-u".into()),
                port: 22,
                jump_host: Some(format!("jump-u@127.0.0.1:{jump_port}")),
                ..Default::default()
            },
            Some("target-pw"),
            Some("jump-pw"),
            "show ip route",
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        assert!(via_jump.contains("TARGET:show ip route"), "{via_jump}");
    }
}
