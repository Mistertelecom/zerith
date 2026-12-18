//! Configuration of `zerith mobile serve`.
//!
//! Precedence, high to low: command-line flags > environment
//! (`ZERITH_MOBILE_*`) > `<paths.root()>/mobile.toml` > defaults.
//!
//! The agent token is a secret: it is never logged, never returned by any
//! route and its `Debug` is redacted.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const DEFAULT_BIND: &str = "127.0.0.1:8787";
pub const DEFAULT_GATEWAY_WAIT_MS: u32 = 25_000;

/// Configuration values as given by one source (flags, env or file). Every
/// field is optional so the layers merge field by field.
#[derive(Clone, Default, PartialEq)]
pub struct MobileConfig {
    pub gateway: Option<String>,
    pub token: Option<String>,
    pub name: Option<String>,
    pub bind: Option<String>,
    pub workspace: Option<PathBuf>,
}

impl std::fmt::Debug for MobileConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MobileConfig")
            .field("gateway", &self.gateway)
            .field("token", &self.token.as_ref().map(|_| "***"))
            .field("name", &self.name)
            .field("bind", &self.bind)
            .field("workspace", &self.workspace)
            .finish()
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FileConfig {
    gateway: Option<String>,
    token: Option<String>,
    name: Option<String>,
    bind: Option<String>,
    workspace: Option<String>,
}

fn clean(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

impl MobileConfig {
    /// Reads `<root>/mobile.toml`. A missing file is an empty layer; a malformed
    /// one is an error whose message carries only the parser's first line (the
    /// full TOML diagnostic can quote the token's value).
    pub fn from_file(root: &Path) -> Result<Self, String> {
        let path = root.join("mobile.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("não foi possível ler {}: {e}", path.display())),
        };
        let parsed: FileConfig = toml::from_str(&text).map_err(|e| {
            format!(
                "{} inválido: {}",
                path.display(),
                first_line(&e.to_string())
            )
        })?;
        Ok(Self {
            gateway: clean(parsed.gateway),
            token: clean(parsed.token),
            name: clean(parsed.name),
            bind: clean(parsed.bind),
            workspace: clean(parsed.workspace).map(PathBuf::from),
        })
    }

    /// Merges flags > env > file. `env` is injectable so tests do not touch the
    /// process environment.
    pub fn load(
        root: &Path,
        flags: &MobileConfig,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let file = Self::from_file(root)?;
        let pick = |flag: Option<&String>, var: &str, file: Option<&String>| -> Option<String> {
            clean(flag.cloned())
                .or_else(|| clean(env(var)))
                .or_else(|| clean(file.cloned()))
        };
        Ok(Self {
            gateway: pick(
                flags.gateway.as_ref(),
                "ZERITH_MOBILE_GATEWAY",
                file.gateway.as_ref(),
            ),
            token: pick(
                flags.token.as_ref(),
                "ZERITH_MOBILE_TOKEN",
                file.token.as_ref(),
            ),
            name: pick(
                flags.name.as_ref(),
                "ZERITH_MOBILE_NAME",
                file.name.as_ref(),
            ),
            bind: pick(
                flags.bind.as_ref(),
                "ZERITH_MOBILE_BIND",
                file.bind.as_ref(),
            ),
            workspace: {
                let flag = flags
                    .workspace
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned());
                let from_file = file
                    .workspace
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned());
                clean(flag)
                    .or_else(|| clean(env("ZERITH_MOBILE_WORKSPACE")))
                    .or_else(|| clean(from_file))
                    .map(PathBuf::from)
            },
        })
    }

    /// Gateway base URL without trailing slashes, when configured.
    pub fn gateway_url(&self) -> Option<String> {
        clean(self.gateway.clone()).map(|g| g.trim_end_matches('/').to_string())
    }

    /// The connector needs both a gateway URL and an agent token.
    pub fn connector_configured(&self) -> bool {
        self.gateway_url().is_some() && clean(self.token.clone()).is_some()
    }

    /// `--bind` value or the contract default.
    pub fn bind_text(&self) -> String {
        clean(self.bind.clone()).unwrap_or_else(|| DEFAULT_BIND.to_string())
    }

    /// Agent display name: `--name`/env/file, else the machine hostname.
    pub fn agent_name(&self) -> String {
        clean(self.name.clone()).unwrap_or_else(hostname)
    }
}

fn first_line(s: &str) -> String {
    s.lines()
        .next()
        .unwrap_or("erro de sintaxe")
        .trim()
        .to_string()
}

/// Parses a listen address and enforces the protocol's hard rule: the local
/// API only ever binds to loopback (`127.0.0.1` or `::1`).
pub fn parse_loopback_bind(text: &str) -> Result<SocketAddr, String> {
    let raw = text.trim();
    let normalized = if let Some(rest) = raw.strip_prefix("localhost:") {
        format!("127.0.0.1:{rest}")
    } else {
        raw.to_string()
    };
    let addr: SocketAddr = normalized.parse().map_err(|_| {
        format!("endereço inválido para --bind: {raw:?} (use 127.0.0.1:8787 ou [::1]:8787)")
    })?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "recusado: a API local só pode ouvir em loopback (127.0.0.1 ou ::1), não em {raw:?}"
        ));
    }
    Ok(addr)
}

/// Base URL a local HTTP client should use to reach `addr`.
pub fn local_url(addr: &SocketAddr) -> String {
    match addr {
        SocketAddr::V4(v4) => format!("http://{}:{}", v4.ip(), v4.port()),
        SocketAddr::V6(v6) => format!("http://[{}]:{}", v6.ip(), v6.port()),
    }
}

/// `COMPUTERNAME`/`HOSTNAME`, or `"desconhecido"`.
pub fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "desconhecido".to_string())
}

/// `windows`, `linux`, `macos` or the raw `std::env::consts::OS`.
pub fn os_name() -> String {
    match std::env::consts::OS {
        "windows" => "windows".to_string(),
        "linux" => "linux".to_string(),
        "macos" => "macos".to_string(),
        other => other.to_string(),
    }
}

pub fn arch_name() -> String {
    std::env::consts::ARCH.to_string()
}

/// Platform tag sent to the gateway in `/agent/poll`.
pub fn platform_tag() -> String {
    os_name()
}

/// Where a conversation without a folder of its own starts: the folder the
/// process was launched from, unless that is meaningless (the exe's own
/// folder, System32/SysWOW64), then the home directory. Mirrors the desktop.
pub fn launch_workspace() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().ok();
    let meaningless = |d: &Path| {
        let s = d.to_string_lossy().to_ascii_lowercase();
        Some(d) == exe_dir.as_deref() || s.ends_with("system32") || s.ends_with("syswow64")
    };
    match cwd {
        Some(d) if !meaningless(&d) => d,
        _ => home,
    }
}

/// The default workspace of this backend: `explicit` (flag/config) when given,
/// else the newest folder still on disk among the sessions, else
/// [`launch_workspace`]. Never creates the database just to read a path.
pub fn default_workspace(explicit: Option<&Path>, db: &Path) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if db.is_file() {
        if let Ok(store) = zerith_sessions::Store::open(db) {
            if let Ok(folders) = store.recent_workspaces(10) {
                if let Some(found) = folders.into_iter().map(PathBuf::from).find(|p| p.is_dir()) {
                    return found;
                }
            }
        }
    }
    launch_workspace()
}

/// Default workspace validation for an explicitly configured folder.
pub fn validate_explicit_workspace(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        Ok(())
    } else {
        Err(format!(
            "workspace não existe ou não é um diretório: {}",
            path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!(
                "zerith-mobile-cfg-{tag}-{}-{}",
                std::process::id(),
                crate::util::random_hex(4)
            ));
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn flags_beat_env_which_beats_file() {
        let d = TempDir::new("precedence");
        std::fs::write(
            d.0.join("mobile.toml"),
            "gateway = \"https://file.example\"\ntoken = \"file-token\"\nname = \"PC-Arquivo\"\nbind = \"127.0.0.1:9001\"\nworkspace = \"/file/ws\"\n",
        )
        .unwrap();
        let env = |k: &str| match k {
            "ZERITH_MOBILE_GATEWAY" => Some("https://env.example/".into()),
            "ZERITH_MOBILE_NAME" => Some("PC-Env".into()),
            "ZERITH_MOBILE_WORKSPACE" => Some(String::new()),
            _ => None,
        };
        let file_only = MobileConfig::load(&d.0, &MobileConfig::default(), no_env).unwrap();
        assert_eq!(
            file_only.gateway_url().as_deref(),
            Some("https://file.example")
        );
        assert_eq!(file_only.token.as_deref(), Some("file-token"));
        assert_eq!(file_only.bind_text(), "127.0.0.1:9001");
        assert_eq!(file_only.workspace, Some(PathBuf::from("/file/ws")));

        let flags = MobileConfig {
            gateway: Some("https://flag.example///".into()),
            token: Some("flag-token".into()),
            name: None,
            bind: None,
            workspace: Some(PathBuf::from("/flag/ws")),
        };
        let merged = MobileConfig::load(&d.0, &flags, env).unwrap();
        assert_eq!(
            merged.gateway_url().as_deref(),
            Some("https://flag.example")
        );
        assert_eq!(merged.token.as_deref(), Some("flag-token"));
        assert_eq!(merged.agent_name(), "PC-Env", "env vence o arquivo");
        assert_eq!(merged.workspace, Some(PathBuf::from("/flag/ws")));
        assert_eq!(
            merged.bind_text(),
            "127.0.0.1:9001",
            "arquivo preenche o resto"
        );
        assert!(merged.connector_configured());
    }

    #[test]
    fn missing_file_is_empty_and_debug_never_prints_the_token() {
        let d = TempDir::new("missing");
        let cfg = MobileConfig::load(&d.0, &MobileConfig::default(), no_env).unwrap();
        assert_eq!(cfg.bind_text(), DEFAULT_BIND);
        assert!(!cfg.connector_configured());
        let with_token = MobileConfig {
            token: Some("super-secret-agent-token".into()),
            ..MobileConfig::default()
        };
        let dbg = format!("{with_token:?}");
        assert!(!dbg.contains("super-secret-agent-token"), "{dbg}");
        assert!(dbg.contains("***"));
    }

    #[test]
    fn malformed_toml_is_an_error_without_echoing_values() {
        let d = TempDir::new("malformed");
        std::fs::write(d.0.join("mobile.toml"), "token = \"super-secret\n").unwrap();
        let err = MobileConfig::from_file(&d.0).unwrap_err();
        assert!(err.contains("mobile.toml"), "{err}");
        assert!(!err.contains("super-secret"), "token vazou: {err}");
    }

    #[test]
    fn only_loopback_binds_are_accepted() {
        assert!(parse_loopback_bind("127.0.0.1:8787").is_ok());
        assert!(parse_loopback_bind("127.0.0.1:0").is_ok());
        assert!(parse_loopback_bind("localhost:8787").is_ok());
        assert!(parse_loopback_bind("[::1]:8787").is_ok());
        for bad in [
            "0.0.0.0:8787",
            "192.168.0.10:8787",
            "::",
            "example.com:80",
            "sem-porta",
        ] {
            assert!(
                parse_loopback_bind(bad).is_err(),
                "{bad} deveria ser recusado"
            );
        }
        let v6 = parse_loopback_bind("[::1]:8787").unwrap();
        assert_eq!(local_url(&v6), "http://[::1]:8787");
        assert_eq!(
            local_url(&parse_loopback_bind("127.0.0.1:8787").unwrap()),
            "http://127.0.0.1:8787"
        );
    }
}
