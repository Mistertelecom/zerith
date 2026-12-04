//! Ajustes > Inventário: the devices the agent can reach, grouped by client.
//!
//! Read-only and secret-free: a row says which vault entry holds a device's
//! password and whether that entry is filled, never its value.

use serde::Serialize;
use tauri::State;
use zerith_core::secrets::{Configured, SecretStore};

use crate::state::AppState;

#[derive(Serialize)]
pub struct DeviceRow {
    pub name: String,
    pub site: Option<String>,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub vendor: String,
    pub role: String,
    pub transport: String,
    /// The jump host the SSH goes through, if any.
    pub jump_host: Option<String>,
    pub legacy_ssh: bool,
    pub vpn: Option<String>,
    pub tags: Vec<String>,
    pub description: Option<String>,
    /// Vault entry name, and whether it holds a value (`None`: no entry named).
    pub secret_ref: Option<String>,
    pub secret_set: Option<bool>,
    pub secret_inherited: bool,
}

#[derive(Serialize)]
pub struct ClientGroup {
    /// `None`: devices with no client.
    pub client: Option<String>,
    pub default_user: Option<String>,
    pub default_jump_host: Option<String>,
    pub default_secret_ref: Option<String>,
    pub default_secret_set: bool,
    pub devices: Vec<DeviceRow>,
}

#[derive(Serialize, Debug, Clone)]
pub struct DeviceProbeResult {
    pub client: Option<String>,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub reachable: bool,
    pub rtt_ms: Option<u64>,
    pub banner: Option<String>,
    pub detail: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct ImportSummary {
    pub added: usize,
    pub updated: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// Whether the vault entry `name` holds a value. The value is read only to
/// test that it exists and is dropped here; it never leaves this function.
fn vault_has(store: &dyn SecretStore, name: &str) -> bool {
    store.get(name).is_ok()
}

fn group(
    devices: Vec<zerith_tools::network::DeviceEntry>,
    clients: Vec<zerith_tools::network::ClientProfile>,
    store: &dyn SecretStore,
) -> Vec<ClientGroup> {
    let profile_for = |client_name: Option<&str>| {
        let c = client_name?.trim();
        if c.is_empty() {
            return None;
        }
        clients
            .iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(c))
    };
    let mut groups: Vec<ClientGroup> = Vec::new();
    for d in devices {
        let prof = profile_for(d.client.as_deref());
        let client_secret_set = prof
            .and_then(|p| p.secret_ref.as_deref())
            .is_some_and(|r| vault_has(store, r));
        let own_secret_set = d.secret_ref.as_deref().map(|n| vault_has(store, n));
        let (secret_set, secret_inherited) = match (own_secret_set, client_secret_set) {
            (Some(true), _) => (Some(true), false),
            (_, true) => (Some(true), true),
            (own, false) => (own, false),
        };
        let row = DeviceRow {
            name: d.name,
            site: d.site,
            host: d.host,
            port: d.port,
            user: d.user,
            vendor: d.vendor.as_str().to_string(),
            role: d.role.as_str().to_string(),
            transport: d.transport.as_str().to_string(),
            jump_host: d.jump_host,
            legacy_ssh: d.legacy_ssh,
            vpn: d.vpn,
            tags: d.tags,
            description: d.description,
            secret_ref: d.secret_ref,
            secret_set,
            secret_inherited,
        };
        // "Alphan" and "alphan" are one client: grouped case-insensitively,
        // shown with the first spelling met.
        let key = d.client.as_deref().map(str::to_lowercase);
        match groups
            .iter_mut()
            .find(|g| g.client.as_deref().map(str::to_lowercase) == key)
        {
            Some(g) => g.devices.push(row),
            None => groups.push(ClientGroup {
                client: d.client,
                default_user: prof.and_then(|p| p.user.clone()),
                default_jump_host: prof.and_then(|p| p.jump_host.clone()),
                default_secret_ref: prof.and_then(|p| p.secret_ref.clone()),
                default_secret_set: client_secret_set,
                devices: vec![row],
            }),
        }
    }
    // Named clients A-Z, the unassigned group last; devices A-Z inside.
    groups.sort_by(|a, b| match (&a.client, &b.client) {
        (Some(x), Some(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    for g in &mut groups {
        g.devices.sort_by_key(|d| d.name.to_lowercase());
    }
    groups
}

/// The global inventory (`<root>/inventory.toml`) plus the current folder's,
/// grouped by client.
#[tauri::command]
pub async fn inventory_list(state: State<'_, AppState>) -> Result<Vec<ClientGroup>, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let clients = zerith_tools::network::load_client_profiles(&here, Some(&root))?;
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        Ok(group(devices, clients, &Configured))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A device as the Inventário form sends it. No password: that goes through
/// [`inventory_set_password`], to the vault.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct DeviceForm {
    pub name: String,
    pub client: Option<String>,
    pub site: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub user: String,
    pub vendor: String,
    pub role: String,
    pub transport: String,
    pub jump_host: Option<String>,
    pub legacy_ssh: bool,
    pub tags: Vec<String>,
    pub description: Option<String>,
    /// The device's previous name and client, when the form renamed it.
    pub previous: Option<(Option<String>, String)>,
}

fn blank_none(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The form as an inventory row: vendor/role/transport parsed, the same
/// SSH token rules `net_connect` applies, and a vault entry of its own when
/// none is set (kept across edits).
fn form_to_entry(
    f: DeviceForm,
    existing: Option<&zerith_tools::network::DeviceEntry>,
) -> Result<zerith_tools::network::DeviceEntry, String> {
    use zerith_tools::network::{DeviceRole, DeviceTransport, Vendor};
    let name = f.name.trim().to_string();
    if name.is_empty() {
        return Err("o nome do equipamento não pode ficar vazio".into());
    }
    let client = blank_none(f.client);
    let vendor =
        Vendor::parse(&f.vendor).ok_or_else(|| format!("fabricante desconhecido: {}", f.vendor))?;
    let role =
        DeviceRole::parse(&f.role).ok_or_else(|| format!("papel desconhecido: {}", f.role))?;
    let transport = DeviceTransport::parse(&f.transport)
        .ok_or_else(|| format!("transporte desconhecido: {}", f.transport))?;
    let port = f.port.unwrap_or(match transport {
        DeviceTransport::Telnet => 23,
        _ => 22,
    });
    let entry = zerith_tools::network::DeviceEntry {
        secret_ref: existing.and_then(|e| e.secret_ref.clone()).or_else(|| {
            Some(zerith_tools::network::derive_secret_ref_name(
                client.as_deref(),
                &name,
            ))
        }),
        enable_secret_ref: existing.and_then(|e| e.enable_secret_ref.clone()),
        identity_file: existing.and_then(|e| e.identity_file.clone()),
        vpn: existing.and_then(|e| e.vpn.clone()),
        serial_port: existing.and_then(|e| e.serial_port.clone()),
        baud_rate: existing.map_or(9600, |e| e.baud_rate),
        name,
        client,
        site: blank_none(f.site),
        host: f.host.trim().to_string(),
        port,
        user: f.user.trim().to_string(),
        vendor,
        role,
        transport,
        jump_host: blank_none(f.jump_host),
        legacy_ssh: f.legacy_ssh,
        tags: f
            .tags
            .into_iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        description: blank_none(f.description),
    };
    // The command net_connect will build must be valid: host, user and jump
    // pass the same injection checks.
    if transport != DeviceTransport::Serial {
        zerith_tools::network::build_connect_command(&entry)?;
    }
    Ok(entry)
}

/// Adds or updates a device in the global inventory. A rename removes the
/// old row first; the vault entry stays the same.
#[tauri::command]
pub async fn inventory_save(state: State<'_, AppState>, device: DeviceForm) -> Result<(), String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let path = root.join("inventory.toml");
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let devices = zerith_tools::network::load_inventory(&here, Some(&root)).unwrap_or_default();
        let lower = |s: Option<&str>| s.map(str::to_lowercase);
        let (old_client, old_name) = device
            .previous
            .clone()
            .unwrap_or_else(|| (device.client.clone(), device.name.clone()));
        let existing = devices.iter().find(|d| {
            d.name == old_name && lower(d.client.as_deref()) == lower(old_client.as_deref())
        });
        let renamed = device.previous.is_some()
            && (old_name != device.name.trim()
                || lower(old_client.as_deref())
                    != lower(blank_none(device.client.clone()).as_deref()));
        let entry = form_to_entry(device, existing)?;
        if renamed {
            zerith_tools::network::remove_inventory_device(
                &path,
                old_client.as_deref(),
                &old_name,
            )?;
        }
        zerith_tools::network::upsert_inventory_device(&path, entry)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Removes a device from the global inventory. Its vault entry is left
/// alone (another device may share it; `zerith secret delete` clears it).
#[tauri::command]
pub async fn inventory_remove(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<bool, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        zerith_tools::network::remove_inventory_device(
            &root.join("inventory.toml"),
            client.as_deref(),
            &name,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The vault entry a device's password goes to: its `secret_ref`, looked up
/// by client and name in the inventory. The window never names the entry, so
/// this screen cannot write over any other secret (an API key, an OAuth
/// token).
fn device_secret_ref(
    devices: &[zerith_tools::network::DeviceEntry],
    client: Option<&str>,
    name: &str,
) -> Result<String, String> {
    let lower = |s: Option<&str>| s.map(str::to_lowercase);
    devices
        .iter()
        .find(|d| d.name == name && lower(d.client.as_deref()) == lower(client))
        .ok_or_else(|| format!("equipamento {name} não está no inventário"))?
        .secret_ref
        .clone()
        .filter(|r| !r.trim().is_empty())
        .ok_or_else(|| {
            format!("{name} não tem secret_ref no inventário; peça ao agente para cadastrar um")
        })
}

/// Stores (or, with an empty `password`, removes) a device's password in the
/// OS vault, under the entry its inventory row names. Nothing is returned:
/// the window asks `inventory_list` again to see the new state.
#[tauri::command]
pub async fn inventory_set_password(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
    password: String,
) -> Result<(), String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        let entry = device_secret_ref(&devices, client.as_deref(), &name)?;
        if password.is_empty() {
            return match Configured.delete(&entry) {
                Ok(()) | Err(zerith_core::secrets::SecretError::NotFound(_)) => Ok(()),
                Err(e) => Err(e.to_string()),
            };
        }
        Configured.set(&entry, &password).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Configures default user, jump host, and vault password for an entire client.
#[tauri::command]
pub async fn inventory_set_client_defaults(
    state: State<'_, AppState>,
    client: String,
    user: Option<String>,
    jump_host: Option<String>,
    password: Option<String>,
) -> Result<(), String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let trimmed = client.trim().to_string();
        if trimmed.is_empty() {
            return Err("nome do cliente não pode ficar vazio".into());
        }
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let existing = zerith_tools::network::load_client_profiles(&here, Some(&root))?
            .into_iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(&trimmed));
        let secret_name = existing
            .as_ref()
            .and_then(|p| p.secret_ref.clone())
            .unwrap_or_else(|| zerith_tools::network::derive_client_secret_ref_name(&trimmed));

        if let Some(pw) = password {
            if pw.is_empty() {
                match Configured.delete(&secret_name) {
                    Ok(()) | Err(zerith_core::secrets::SecretError::NotFound(_)) => {}
                    Err(e) => return Err(e.to_string()),
                }
            } else {
                Configured
                    .set(&secret_name, &pw)
                    .map_err(|e| e.to_string())?;
            }
        }

        let profile = zerith_tools::network::ClientProfile {
            name: trimmed,
            user: blank_none(user),
            secret_ref: Some(secret_name),
            jump_host: blank_none(jump_host),
            vpn: existing.and_then(|p| p.vpn),
        };
        zerith_tools::network::upsert_client_profile(&root.join("inventory.toml"), profile)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn jump_endpoint(raw: &str) -> (String, u16) {
    let trimmed = raw.trim();
    let without_user = trimmed.rsplit_once('@').map_or(trimmed, |(_, h)| h);
    match without_user
        .rsplit_once(':')
        .and_then(|(h, p)| p.parse::<u16>().ok().map(|port| (h, port)))
    {
        Some((h, port)) => (h.trim_matches(['[', ']']).to_string(), port),
        None => (without_user.trim_matches(['[', ']']).to_string(), 22),
    }
}

fn probe_device_sync(dev: &zerith_tools::network::DeviceEntry) -> DeviceProbeResult {
    use std::io::Read;
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::{Duration, Instant};

    if dev.transport == zerith_tools::network::DeviceTransport::Serial {
        return DeviceProbeResult {
            client: dev.client.clone(),
            name: dev.name.clone(),
            host: dev.host.clone(),
            port: dev.port,
            reachable: false,
            rtt_ms: None,
            banner: None,
            detail: "serial (não testável via TCP)".into(),
        };
    }

    let (probe_host, probe_port, prefix) = match dev.jump_host.as_deref().map(str::trim) {
        Some(j) if !j.is_empty() => {
            let (jh, jp) = jump_endpoint(j);
            (jh.clone(), jp, format!("via jump {jh}:{jp} — "))
        }
        _ => (dev.host.clone(), dev.port, String::new()),
    };

    let timeout = Duration::from_millis(2500);
    let addr_str = format!("{probe_host}:{probe_port}");
    let Ok(mut addrs) = addr_str.to_socket_addrs() else {
        return DeviceProbeResult {
            client: dev.client.clone(),
            name: dev.name.clone(),
            host: dev.host.clone(),
            port: dev.port,
            reachable: false,
            rtt_ms: None,
            banner: None,
            detail: format!("{prefix}DNS/endereço inválido: {probe_host}"),
        };
    };
    let Some(sock_addr) = addrs.next() else {
        return DeviceProbeResult {
            client: dev.client.clone(),
            name: dev.name.clone(),
            host: dev.host.clone(),
            port: dev.port,
            reachable: false,
            rtt_ms: None,
            banner: None,
            detail: format!("{prefix}endereço não resolvido: {probe_host}"),
        };
    };

    let t0 = Instant::now();
    match TcpStream::connect_timeout(&sock_addr, timeout) {
        Ok(mut stream) => {
            let rtt_ms = t0.elapsed().as_millis() as u64;
            let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
            let mut buf = [0u8; 160];
            let banner = stream
                .read(&mut buf)
                .ok()
                .filter(|&n| n > 0)
                .map(|n| {
                    String::from_utf8_lossy(&buf[..n])
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(120)
                        .collect::<String>()
                        .trim()
                        .to_string()
                })
                .filter(|s| !s.is_empty());
            let detail = match &banner {
                Some(b) => format!("{prefix}TCP {probe_port} ok ({rtt_ms} ms) · {b}"),
                None => format!("{prefix}TCP {probe_port} ok ({rtt_ms} ms)"),
            };
            DeviceProbeResult {
                client: dev.client.clone(),
                name: dev.name.clone(),
                host: dev.host.clone(),
                port: dev.port,
                reachable: true,
                rtt_ms: Some(rtt_ms),
                banner,
                detail,
            }
        }
        Err(e) => DeviceProbeResult {
            client: dev.client.clone(),
            name: dev.name.clone(),
            host: dev.host.clone(),
            port: dev.port,
            reachable: false,
            rtt_ms: None,
            banner: None,
            detail: format!("{prefix}{probe_host}:{probe_port} inacessível ({e})"),
        },
    }
}

/// Tests TCP/SSH reachability for one device (`name` + optional `client`),
/// all devices of a client, or the whole inventory.
#[tauri::command]
pub async fn inventory_test(
    state: State<'_, AppState>,
    client: Option<String>,
    name: Option<String>,
) -> Result<Vec<DeviceProbeResult>, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        let lower = |s: Option<&str>| s.map(|v| v.trim().to_ascii_lowercase());
        let c_want = lower(client.as_deref());
        let n_want = lower(name.as_deref());
        let targets: Vec<_> = devices
            .into_iter()
            .filter(|d| {
                let client_ok = c_want.as_ref().map_or(true, |cw| {
                    d.client
                        .as_deref()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .as_ref()
                        == Some(cw)
                });
                let name_ok = n_want
                    .as_ref()
                    .map_or(true, |nw| d.name.trim().to_ascii_lowercase() == *nw);
                client_ok && name_ok
            })
            .collect();
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut results = Vec::with_capacity(targets.len());
        for chunk in targets.chunks(16) {
            let mut batch: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|dev| scope.spawn(move || probe_device_sync(dev)))
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            results.append(&mut batch);
        }
        Ok(results)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Parses an OpenSSH `~/.ssh/config` file into inventory [`DeviceForm`] candidates.
pub(crate) fn parse_ssh_config(raw: &str) -> Vec<DeviceForm> {
    let mut out = Vec::new();
    let mut aliases: Vec<String> = Vec::new();
    let mut hostname: Option<String> = None;
    let mut user: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut jump_host: Option<String> = None;

    let flush = |out: &mut Vec<DeviceForm>,
                 aliases: &mut Vec<String>,
                 hostname: &mut Option<String>,
                 user: &mut Option<String>,
                 port: &mut Option<u16>,
                 jump_host: &mut Option<String>| {
        let host_val = hostname.take();
        let user_val = user.take().unwrap_or_default();
        let port_val = port.take();
        let jump_val = jump_host.take();
        for alias in aliases.drain(..) {
            if alias.contains('*') || alias.contains('?') || alias.starts_with('!') {
                continue;
            }
            let target_host = host_val.clone().unwrap_or_else(|| alias.clone());
            if target_host.trim().is_empty() {
                continue;
            }
            out.push(DeviceForm {
                name: alias,
                client: None,
                site: None,
                host: target_host,
                port: port_val,
                user: user_val.clone(),
                vendor: "linux".into(),
                role: "server".into(),
                transport: "ssh".into(),
                jump_host: jump_val.clone(),
                legacy_ssh: false,
                tags: vec!["ssh-config".into()],
                description: None,
                previous: None,
            });
        }
    };

    for line in raw.lines() {
        let clean = line.split('#').next().unwrap_or("").trim();
        if clean.is_empty() {
            continue;
        }
        let mut parts = clean.splitn(2, |c: char| c.is_whitespace() || c == '=');
        let Some(k) = parts.next() else { continue };
        let val = parts
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('=')
            .trim();
        if val.is_empty() {
            continue;
        }
        match k.to_ascii_lowercase().as_str() {
            "host" => {
                flush(
                    &mut out,
                    &mut aliases,
                    &mut hostname,
                    &mut user,
                    &mut port,
                    &mut jump_host,
                );
                aliases = val.split_whitespace().map(str::to_string).collect();
            }
            "hostname" => hostname = Some(val.to_string()),
            "user" => user = Some(val.to_string()),
            "port" => port = val.parse::<u16>().ok(),
            "proxyjump" if !val.eq_ignore_ascii_case("none") => jump_host = Some(val.to_string()),
            _ => {}
        }
    }
    flush(
        &mut out,
        &mut aliases,
        &mut hostname,
        &mut user,
        &mut port,
        &mut jump_host,
    );
    out
}

/// Reads `~/.ssh/config` and returns parsed device candidates without modifying `inventory.toml`.
#[tauri::command]
pub async fn inventory_import_ssh_config() -> Result<Vec<DeviceForm>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .ok_or_else(|| "diretório HOME não encontrado".to_string())?;
        let path = home.join(".ssh").join("config");
        if !path.is_file() {
            return Err(format!("arquivo {} não encontrado", path.display()));
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("erro lendo {}: {e}", path.display()))?;
        Ok(parse_ssh_config(&raw))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Imports a batch of devices into `<root>/inventory.toml`.
#[tauri::command]
pub async fn inventory_import_batch(
    state: State<'_, AppState>,
    devices: Vec<DeviceForm>,
    overwrite: bool,
) -> Result<ImportSummary, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let path = root.join("inventory.toml");
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let existing =
            zerith_tools::network::load_inventory(&here, Some(&root)).unwrap_or_default();
        let mut by_key: std::collections::HashMap<String, zerith_tools::network::DeviceEntry> =
            existing
                .into_iter()
                .map(|d| (d.composite_key(), d))
                .collect();

        let mut summary = ImportSummary {
            added: 0,
            updated: 0,
            skipped: 0,
            errors: Vec::new(),
        };

        for form in devices {
            let label = form.name.clone();
            let entry = match form_to_entry(form, None) {
                Ok(e) => e,
                Err(e) => {
                    summary.errors.push(format!("{label}: {e}"));
                    continue;
                }
            };
            let key = entry.composite_key();
            let existed = by_key.contains_key(&key);
            if existed && !overwrite {
                summary.skipped += 1;
                continue;
            }
            let entry = match by_key.get(&key).and_then(|old| old.secret_ref.clone()) {
                Some(kept_secret) => zerith_tools::network::DeviceEntry {
                    secret_ref: Some(kept_secret),
                    ..entry
                },
                None => entry,
            };
            match zerith_tools::network::upsert_inventory_device(&path, entry.clone()) {
                Ok(()) => {
                    by_key.insert(key, entry);
                    if existed {
                        summary.updated += 1;
                    } else {
                        summary.added += 1;
                    }
                }
                Err(e) => summary.errors.push(format!("{label}: {e}")),
            }
        }
        Ok(summary)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use zerith_core::secrets::SecretError;
    use zerith_tools::network::DeviceEntry;

    struct Vault(Mutex<HashMap<String, String>>);
    impl SecretStore for Vault {
        fn get(&self, n: &str) -> Result<String, SecretError> {
            self.0
                .lock()
                .unwrap()
                .get(n)
                .cloned()
                .ok_or_else(|| SecretError::NotFound(n.into()))
        }
        fn set(&self, n: &str, v: &str) -> Result<(), SecretError> {
            self.0.lock().unwrap().insert(n.into(), v.into());
            Ok(())
        }
        fn delete(&self, n: &str) -> Result<(), SecretError> {
            self.0.lock().unwrap().remove(n);
            Ok(())
        }
    }

    #[test]
    fn devices_are_grouped_by_client_and_no_secret_value_leaves() {
        let vault = Vault(Mutex::new(HashMap::new()));
        vault.set("alphan_cisco", "s3cret-value").unwrap();
        let dev = |name: &str, client: Option<&str>, secret: Option<&str>| DeviceEntry {
            name: name.into(),
            client: client.map(Into::into),
            host: "10.0.0.1".into(),
            secret_ref: secret.map(Into::into),
            ..Default::default()
        };
        let groups = group(
            vec![
                dev("core-01", Some("Alphan"), Some("alphan_cisco")),
                dev("lab", None, None),
                dev("borda", Some("alphan"), Some("missing")),
                dev("olt", Some("Facilnet"), None),
            ],
            vec![zerith_tools::network::ClientProfile {
                name: "Facilnet".into(),
                user: Some("noc".into()),
                secret_ref: Some("facilnet_default".into()),
                jump_host: None,
                vpn: None,
            }],
            &vault,
        );
        vault.set("facilnet_default", "client-pass").unwrap();
        let names: Vec<_> = groups.iter().map(|g| g.client.clone()).collect();
        assert_eq!(
            names,
            [Some("Alphan".into()), Some("Facilnet".into()), None]
        );
        // borda and core-01, A-Z, under one Alphan.
        let alphan = &groups[0].devices;
        let order: Vec<_> = alphan.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(order, ["borda", "core-01"]);
        assert_eq!(alphan[0].secret_set, Some(false));
        assert_eq!(alphan[1].secret_set, Some(true));
        assert!(!alphan[1].secret_inherited);
        let json = serde_json::to_string(&groups).unwrap();
        assert!(!json.contains("s3cret-value"), "{json}");

        let groups2 = group(
            vec![dev("olt", Some("Facilnet"), None)],
            vec![zerith_tools::network::ClientProfile {
                name: "Facilnet".into(),
                user: Some("noc".into()),
                secret_ref: Some("facilnet_default".into()),
                jump_host: None,
                vpn: None,
            }],
            &vault,
        );
        assert_eq!(groups2[0].devices[0].secret_set, Some(true));
        assert!(groups2[0].devices[0].secret_inherited);
        assert!(groups2[0].default_secret_set);
    }

    #[test]
    fn ssh_config_parser_handles_hosts_ports_jump_and_ignores_wildcards() {
        let raw = r#"
# ignore wildcards
Host *
  ServerAliveInterval 60

Host core-sp bng-sp
  HostName 198.18.0.10
  User noc
  Port 2222
  ProxyJump bastion@198.18.0.1

Host edge-*
  User root
"#;
        let parsed = parse_ssh_config(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "core-sp");
        assert_eq!(parsed[0].host, "198.18.0.10");
        assert_eq!(parsed[0].user, "noc");
        assert_eq!(parsed[0].port, Some(2222));
        assert_eq!(parsed[0].jump_host.as_deref(), Some("bastion@198.18.0.1"));
        assert_eq!(parsed[1].name, "bng-sp");
    }

    /// The password goes only to the entry the device's own row names.
    #[test]
    fn a_password_goes_to_the_devices_own_vault_entry() {
        let dev = |name: &str, client: Option<&str>, secret: Option<&str>| DeviceEntry {
            name: name.into(),
            client: client.map(Into::into),
            host: "10.0.0.1".into(),
            secret_ref: secret.map(Into::into),
            ..Default::default()
        };
        let inv = [
            dev("cisco-core", Some("AlphanNet"), Some("alphan-cisco-core")),
            dev("cisco-core", Some("Outro"), Some("outro-cisco")),
            dev("lab", None, None),
        ];
        assert_eq!(
            device_secret_ref(&inv, Some("alphannet"), "cisco-core").unwrap(),
            "alphan-cisco-core"
        );
        assert_eq!(
            device_secret_ref(&inv, Some("Outro"), "cisco-core").unwrap(),
            "outro-cisco"
        );
        assert!(device_secret_ref(&inv, None, "lab").is_err());
        assert!(device_secret_ref(&inv, Some("AlphanNet"), "anthropic").is_err());
    }

    fn form(name: &str, host: &str, user: &str) -> DeviceForm {
        DeviceForm {
            name: name.into(),
            client: Some("AlphanNet".into()),
            site: Some(" ".into()),
            host: host.into(),
            port: None,
            user: user.into(),
            vendor: "cisco_iosxe".into(),
            role: "core".into(),
            transport: "ssh".into(),
            jump_host: Some("198.18.251.1".into()),
            legacy_ssh: true,
            tags: vec!["bng".into(), " ".into()],
            description: None,
            previous: None,
        }
    }

    #[test]
    fn the_device_form_becomes_a_checked_inventory_row() {
        let e = form_to_entry(form("cisco-core", "172.25.254.1", "alex"), None).unwrap();
        assert_eq!(e.port, 22);
        assert_eq!(e.site, None);
        assert_eq!(e.tags, ["bng"]);
        assert_eq!(e.jump_host.as_deref(), Some("198.18.251.1"));
        // A vault entry of its own when none is set.
        assert!(
            e.secret_ref.as_deref().is_some_and(|r| r.contains("cisco")),
            "{:?}",
            e.secret_ref
        );
        // An edit keeps the entry the device already had.
        let kept = form_to_entry(
            form("cisco-core", "172.25.254.1", "alex"),
            Some(&DeviceEntry {
                secret_ref: Some("alphan-cisco-core".into()),
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(kept.secret_ref.as_deref(), Some("alphan-cisco-core"));
        // Flag/shell injection in host or user, an unknown vendor, no name.
        assert!(form_to_entry(form("x", "-oProxyCommand=calc", "a"), None).is_err());
        assert!(form_to_entry(form("x", "10.0.0.1", "a;rm -rf"), None).is_err());
        let mut bad = form("x", "10.0.0.1", "a");
        bad.vendor = "nokia_magic".into();
        assert!(form_to_entry(bad, None).is_err());
        assert!(form_to_entry(form(" ", "10.0.0.1", "a"), None).is_err());
    }
}
