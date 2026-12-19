//! Desktop "Dispositivos" tab: manages the embedded `zerith-mobile` server +
//! gateway connector, saves `<root>/mobile.toml` (never returning the token),
//! and generates pairing QR codes as self-contained SVG.

use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zerith_core::Paths;
use zerith_mobile::config::{MobileConfig, DEFAULT_BIND};
use zerith_mobile::engine::RuntimeExecutor;
use zerith_mobile::gateway::{start_connector, ConnectorHandle, ConnectorOptions};
use zerith_mobile::hub::MobileHub;
use zerith_mobile::pairing::qr_svg;
use zerith_mobile::server::{error_from_body, local_request, MobileServer};
use zerith_mobile::util::{format_pair_code, pairing_deep_link};

struct RunningMobile {
    server: MobileServer,
    hub: MobileHub,
    connector: Option<ConnectorHandle>,
    connector_error: Option<String>,
}

impl Drop for RunningMobile {
    fn drop(&mut self) {
        if let Some(mut c) = self.connector.take() {
            c.stop();
        }
        self.server.stop();
    }
}

fn slot() -> &'static Mutex<Option<RunningMobile>> {
    static SLOT: OnceLock<Mutex<Option<RunningMobile>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Stops the embedded mobile server and gateway connector when the Desktop exits.
pub fn shutdown() {
    if let Ok(mut guard) = slot().lock() {
        guard.take();
    }
}

/// Starts the embedded mobile connector in the background on Desktop launch
/// when `mobile.toml` already has a gateway and token configured.
pub fn auto_start_if_configured() {
    let paths = Paths::with_root(crate::data_root());
    if let Ok(cfg) = load_config(&paths) {
        if cfg.connector_configured() {
            let _ = mobile_start();
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileStatusView {
    pub gateway: String,
    pub name: String,
    pub bind: String,
    pub has_token: bool,
    pub running: bool,
    pub managed_by_desktop: bool,
    pub server_url: String,
    pub connector_state: String,
    pub last_error: Option<String>,
    pub config_path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileConfigInput {
    pub gateway: Option<String>,
    pub token: Option<String>,
    pub name: Option<String>,
    pub bind: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePairingView {
    pub code: String,
    pub gateway_url: String,
    pub deep_link: String,
    pub qr_svg: String,
}

#[derive(Debug, Clone, Serialize)]
struct TomlFile<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
}

fn load_config(paths: &Paths) -> Result<MobileConfig, String> {
    MobileConfig::load(paths.root(), &MobileConfig::default(), |k| {
        std::env::var(k).ok()
    })
}

fn server_url_from_bind(bind: &str) -> String {
    let trimmed = bind.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

fn build_status(paths: &Paths) -> Result<MobileStatusView, String> {
    let cfg = load_config(paths)?;
    let bind = cfg.bind_text();
    let config_path = paths
        .root()
        .join("mobile.toml")
        .to_string_lossy()
        .into_owned();
    let has_token = cfg.token.as_deref().is_some_and(|t| !t.trim().is_empty());
    let gateway = cfg.gateway.clone().unwrap_or_default();
    let name = cfg.agent_name();

    if let Ok(guard) = slot().lock() {
        if let Some(run) = guard.as_ref() {
            let conn = run.hub.connector_view();
            let online = conn["online"].as_bool().unwrap_or(false);
            let conn_state = if run.connector.is_none() {
                if cfg.connector_configured() {
                    "error"
                } else {
                    "unconfigured"
                }
            } else if online {
                "online"
            } else {
                "connecting"
            };
            let last_error = run.connector_error.clone().or_else(|| {
                conn["lastError"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            });
            return Ok(MobileStatusView {
                gateway,
                name,
                bind,
                has_token,
                running: true,
                managed_by_desktop: true,
                server_url: run.server.url(),
                connector_state: conn_state.to_string(),
                last_error,
                config_path,
            });
        }
    }

    // Not managed by Desktop: check if `zerith mobile serve` is already running externally.
    let url = server_url_from_bind(&bind);
    if let Ok((200, raw)) = local_request("GET", &format!("{url}/v1/connector"), None) {
        let body: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        let online = body["online"].as_bool().unwrap_or(false);
        let state = if online {
            "online"
        } else if body["configured"].as_bool().unwrap_or(false) {
            "connecting"
        } else {
            "unconfigured"
        };
        let last_error = body["lastError"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        return Ok(MobileStatusView {
            gateway,
            name,
            bind,
            has_token,
            running: true,
            managed_by_desktop: false,
            server_url: url,
            connector_state: state.to_string(),
            last_error,
            config_path,
        });
    }

    Ok(MobileStatusView {
        gateway,
        name,
        bind,
        has_token,
        running: false,
        managed_by_desktop: false,
        server_url: url,
        connector_state: if cfg.connector_configured() {
            "stopped"
        } else {
            "unconfigured"
        }
        .to_string(),
        last_error: None,
        config_path,
    })
}

#[tauri::command]
pub fn mobile_status() -> Result<MobileStatusView, String> {
    let paths = Paths::with_root(crate::data_root());
    build_status(&paths)
}

#[tauri::command]
pub fn mobile_save_config(input: MobileConfigInput) -> Result<MobileStatusView, String> {
    let root = crate::data_root();
    let paths = Paths::with_root(&root);
    let current = MobileConfig::from_file(&root).unwrap_or_default();

    let clean_opt = |v: Option<String>| -> Option<String> {
        v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };
    let gateway = clean_opt(input.gateway).map(|g| g.trim_end_matches('/').to_string());
    let name = clean_opt(input.name);
    let bind = clean_opt(input.bind).or_else(|| Some(DEFAULT_BIND.to_string()));
    if let Some(b) = &bind {
        zerith_mobile::config::parse_loopback_bind(b)?;
    }
    // Leaving the token input empty preserves the previously saved token.
    let token = clean_opt(input.token).or(current.token);
    let workspace = current.workspace.map(|p| p.to_string_lossy().into_owned());

    std::fs::create_dir_all(&root)
        .map_err(|e| format!("não foi possível criar pasta de dados: {e}"))?;
    let path = root.join("mobile.toml");
    let toml_text = format!(
        "# Gerenciado pelo Zerith Desktop (Ajustes > Dispositivos).\n\n{}\n",
        serialize_mobile_toml(TomlFile {
            gateway: gateway.as_deref(),
            token: token.as_deref(),
            name: name.as_deref(),
            bind: bind.as_deref(),
            workspace,
        })
    );
    std::fs::write(&path, toml_text)
        .map_err(|e| format!("não foi possível gravar {}: {e}", path.display()))?;
    build_status(&paths)
}

fn serialize_mobile_toml(f: TomlFile<'_>) -> String {
    let mut lines = Vec::new();
    let push_kv = |out: &mut Vec<String>, k: &str, v: &str| {
        if let Ok(q) = serde_json::to_string(v) {
            out.push(format!("{k} = {q}"));
        }
    };
    if let Some(g) = f.gateway {
        push_kv(&mut lines, "gateway", g);
    }
    if let Some(t) = f.token {
        push_kv(&mut lines, "token", t);
    }
    if let Some(n) = f.name {
        push_kv(&mut lines, "name", n);
    }
    if let Some(b) = f.bind {
        push_kv(&mut lines, "bind", b);
    }
    if let Some(w) = f.workspace.as_deref() {
        push_kv(&mut lines, "workspace", w);
    }
    lines.join("\n")
}

#[tauri::command]
pub fn mobile_start() -> Result<MobileStatusView, String> {
    let paths = Paths::with_root(crate::data_root());
    let cfg = load_config(&paths)?;
    let bind = cfg.bind_text();
    zerith_mobile::config::parse_loopback_bind(&bind)?;

    {
        let mut guard = slot()
            .lock()
            .map_err(|_| "estado interno do conector ocupado".to_string())?;
        if guard.is_some() {
            drop(guard);
            return build_status(&paths);
        }
        let hub = MobileHub::new(paths.clone(), cfg, Arc::new(RuntimeExecutor));
        let server = MobileServer::start(hub.clone())?;
        let url = server.url();
        let (connector, connector_error) =
            if hub.outbox.is_some() && hub.config.connector_configured() {
                match start_connector(&hub, &url, ConnectorOptions::default()) {
                    Ok(handle) => (Some(handle), None),
                    Err(e) => (None, Some(e)),
                }
            } else {
                (None, None)
            };
        *guard = Some(RunningMobile {
            server,
            hub,
            connector,
            connector_error,
        });
    }
    build_status(&paths)
}

#[tauri::command]
pub fn mobile_stop() -> Result<MobileStatusView, String> {
    shutdown();
    let paths = Paths::with_root(crate::data_root());
    build_status(&paths)
}

#[tauri::command]
pub fn mobile_reconnect() -> Result<MobileStatusView, String> {
    shutdown();
    mobile_start()
}

#[tauri::command]
pub fn mobile_pair() -> Result<MobilePairingView, String> {
    let paths = Paths::with_root(crate::data_root());
    let status = build_status(&paths)?;
    if !status.running {
        return Err("Inicie o conector primeiro para gerar o QR Code de pareamento.".into());
    }
    let endpoint = format!("{}/v1/pairing", status.server_url.trim_end_matches('/'));
    let (http_status, raw) = local_request("POST", &endpoint, None)
        .map_err(|e| format!("não foi possível falar com o conector local: {e}"))?;
    if http_status >= 400 {
        return Err(error_from_body(http_status, &raw));
    }
    let body: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("resposta inválida do conector local: {e}"))?;
    let code_raw = body["code"]
        .as_str()
        .ok_or_else(|| "resposta do gateway sem código de pareamento.".to_string())?;
    let gateway_url = body["gatewayUrl"]
        .as_str()
        .unwrap_or(&status.gateway)
        .to_string();
    let code = format_pair_code(code_raw);
    let deep_link = body["deepLink"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| pairing_deep_link(&gateway_url, &code));
    let svg = qr_svg(&deep_link)?;
    Ok(MobilePairingView {
        code,
        gateway_url,
        deep_link,
        qr_svg: svg,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDeviceView {
    pub id: String,
    pub name: String,
    pub platform: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_seen_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevicesResponse {
    pub devices: Vec<PairedDeviceView>,
    pub supported: bool,
}

#[tauri::command]
pub fn mobile_paired_devices() -> Result<PairedDevicesResponse, String> {
    let paths = Paths::with_root(crate::data_root());
    let status = build_status(&paths)?;
    if !status.running {
        return Ok(PairedDevicesResponse {
            devices: Vec::new(),
            supported: false,
        });
    }
    let endpoint = format!(
        "{}/v1/paired-devices",
        status.server_url.trim_end_matches('/')
    );
    let Ok((http_status, raw)) = local_request("GET", &endpoint, None) else {
        return Ok(PairedDevicesResponse {
            devices: Vec::new(),
            supported: false,
        });
    };
    if http_status == 404 {
        return Ok(PairedDevicesResponse {
            devices: Vec::new(),
            supported: false,
        });
    }
    if http_status >= 400 {
        return Err(error_from_body(http_status, &raw));
    }
    let body: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("resposta inválida do conector local: {e}"))?;
    let supported = body["supported"].as_bool().unwrap_or(true);
    let devices = body["devices"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|d| serde_json::from_value::<PairedDeviceView>(d.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    Ok(PairedDevicesResponse { devices, supported })
}
