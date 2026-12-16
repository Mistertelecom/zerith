//! Ajustes > Inventário: the devices the agent can reach, grouped by client.
//!
//! Read-only and secret-free: a row says which vault entry holds a device's
//! password and whether that entry is filled, never its value.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{Emitter, State};
use zerith_core::secrets::{Configured, SecretStore};

use crate::state::AppState;

const WG_CACHE_TTL: Duration = Duration::from_secs(15);
type WgCacheEntry = (Instant, Vec<zerith_tools::network::SystemTunnel>);
type WgCache = Mutex<Option<WgCacheEntry>>;
static WG_CACHE: OnceLock<WgCache> = OnceLock::new();

fn wg_cache() -> &'static WgCache {
    WG_CACHE.get_or_init(Default::default)
}

fn try_cached_wireguard_tunnels() -> Option<Vec<zerith_tools::network::SystemTunnel>> {
    let guard = wg_cache().lock().ok()?;
    let (at, list) = guard.as_ref()?;
    if at.elapsed() < WG_CACHE_TTL {
        Some(list.clone())
    } else {
        None
    }
}

fn cached_wireguard_tunnels(force: bool) -> Vec<zerith_tools::network::SystemTunnel> {
    let cached = (!force).then(try_cached_wireguard_tunnels).flatten();
    if let Some(tunnels) = cached {
        return tunnels;
    }
    let fresh = zerith_tools::network::system_wireguard_tunnels();
    if let Ok(mut guard) = wg_cache().lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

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
    pub fallback_access: Vec<zerith_tools::network::AccessEndpoint>,
    pub tags: Vec<String>,
    pub description: Option<String>,
    /// Vault entry name, and whether it holds a value (`None`: no entry named).
    pub secret_ref: Option<String>,
    pub secret_set: Option<bool>,
    pub secret_inherited: bool,
    /// Passively observed device details (never overrides user-chosen `name`).
    pub observed_hostname: Option<String>,
    pub detected_os: Option<String>,
    pub last_reachable: Option<bool>,
    pub last_seen_at: Option<i64>,
    pub last_rtt_ms: Option<u64>,
    pub last_detail: Option<String>,
}

#[derive(Serialize)]
pub struct ClientGroup {
    /// `None`: devices with no client.
    pub client: Option<String>,
    pub default_user: Option<String>,
    pub default_jump_host: Option<String>,
    pub default_vpn: Option<String>,
    pub default_secret_ref: Option<String>,
    pub default_secret_set: bool,
    pub vpn_status: Option<zerith_tools::network::ClientVpnStatus>,
    pub devices: Vec<DeviceRow>,
}

#[derive(Serialize, Debug, Clone)]
pub struct ClientVpnEntry {
    pub client: Option<String>,
    pub vpn_status: zerith_tools::network::ClientVpnStatus,
}

#[derive(Serialize, Debug, Clone)]
pub struct DeviceProbeResult {
    pub client: Option<String>,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub reachable: Option<bool>,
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

#[derive(Serialize, Debug, Clone)]
pub struct ZabbixPreset {
    pub workflow_name: String,
    pub url: String,
    pub token_secret: Option<String>,
    pub auth_mode: String,
    pub insecure_tls: bool,
}

/// Whether the vault entry `name` holds a value. The value is read only to
/// test that it exists and is dropped here; it never leaves this function.
fn vault_has(store: &dyn SecretStore, name: &str) -> bool {
    store.get(name).is_ok()
}

#[cfg_attr(not(test), allow(dead_code))]
fn group(
    devices: Vec<zerith_tools::network::DeviceEntry>,
    clients: Vec<zerith_tools::network::ClientProfile>,
    store: &dyn SecretStore,
) -> Vec<ClientGroup> {
    group_with_state(devices, clients, store, &BTreeMap::new(), Some(&[]), &[])
}

fn group_with_state(
    devices: Vec<zerith_tools::network::DeviceEntry>,
    clients: Vec<zerith_tools::network::ClientProfile>,
    store: &dyn SecretStore,
    states: &BTreeMap<String, zerith_tools::network::DeviceObservedState>,
    tunnels: Option<&[zerith_tools::network::SystemTunnel]>,
    vpn_profiles: &[zerith_tools::network::WireGuardProfile],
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
    let mut vault_cache: HashMap<String, bool> = HashMap::new();
    let mut cached_vault_has = |name: &str| -> bool {
        if let Some(&v) = vault_cache.get(name) {
            return v;
        }
        let v = vault_has(store, name);
        vault_cache.insert(name.to_string(), v);
        v
    };
    struct Bucket<'a> {
        client: Option<String>,
        prof: Option<&'a zerith_tools::network::ClientProfile>,
        client_secret_set: bool,
        entries: Vec<zerith_tools::network::DeviceEntry>,
        rows: Vec<DeviceRow>,
    }
    let mut buckets: Vec<Bucket<'_>> = Vec::new();
    for d in devices {
        let prof = profile_for(d.client.as_deref());
        let client_secret_set = prof
            .and_then(|p| p.secret_ref.as_deref())
            .is_some_and(&mut cached_vault_has);
        let own_secret_set = d.secret_ref.as_deref().map(&mut cached_vault_has);
        let (secret_set, secret_inherited) = match (own_secret_set, client_secret_set) {
            (Some(true), _) => (Some(true), false),
            (_, true) => (Some(true), true),
            (own, false) => (own, false),
        };
        let obs = states.get(&d.composite_key());
        let row = DeviceRow {
            name: d.name.clone(),
            site: d.site.clone(),
            host: d.host.clone(),
            port: d.port,
            user: d.user.clone(),
            vendor: d.vendor.as_str().to_string(),
            role: d.role.as_str().to_string(),
            transport: d.transport.as_str().to_string(),
            jump_host: d.jump_host.clone(),
            legacy_ssh: d.legacy_ssh,
            vpn: d.vpn.clone(),
            fallback_access: d.fallback_access.clone(),
            tags: d.tags.clone(),
            description: d.description.clone(),
            secret_ref: d.secret_ref.clone(),
            secret_set,
            secret_inherited,
            observed_hostname: obs.and_then(|o| o.observed_hostname.clone()),
            detected_os: obs.and_then(|o| o.detected_os.clone()),
            last_reachable: obs.and_then(|o| o.last_reachable),
            last_seen_at: obs.and_then(|o| o.last_seen_at),
            last_rtt_ms: obs.and_then(|o| o.last_rtt_ms),
            last_detail: obs.and_then(|o| o.last_detail.clone()),
        };
        // "Acme" and "acme" are one client: grouped case-insensitively,
        // shown with the first spelling met.
        let key = d.client.as_deref().map(str::to_lowercase);
        match buckets
            .iter_mut()
            .find(|g| g.client.as_deref().map(str::to_lowercase) == key)
        {
            Some(b) => {
                b.entries.push(d);
                b.rows.push(row);
            }
            None => buckets.push(Bucket {
                client: d.client.clone(),
                prof,
                client_secret_set,
                entries: vec![d],
                rows: vec![row],
            }),
        }
    }
    let mut groups: Vec<ClientGroup> = buckets
        .into_iter()
        .map(|mut b| {
            b.rows.sort_by_key(|d| d.name.to_lowercase());
            let default_vpn = b.prof.and_then(|p| p.vpn.clone());
            let vpn_status = tunnels.map(|tuns| {
                zerith_tools::network::evaluate_client_vpn_status(
                    default_vpn.as_deref(),
                    &b.entries,
                    tuns,
                    vpn_profiles,
                )
            });
            ClientGroup {
                client: b.client,
                default_user: b.prof.and_then(|p| p.user.clone()),
                default_jump_host: b.prof.and_then(|p| p.jump_host.clone()),
                default_vpn,
                default_secret_ref: b.prof.and_then(|p| p.secret_ref.clone()),
                default_secret_set: b.client_secret_set,
                vpn_status,
                devices: b.rows,
            }
        })
        .collect();
    // Named clients A-Z, the unassigned group last; devices A-Z inside.
    groups.sort_by(|a, b| match (&a.client, &b.client) {
        (Some(x), Some(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    groups
}

/// The global inventory (`<root>/inventory.toml`) plus the current folder's,
/// grouped by client. Returns immediately without spawning PowerShell/wg.
#[tauri::command]
pub async fn inventory_list(state: State<'_, AppState>) -> Result<Vec<ClientGroup>, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let clients = zerith_tools::network::load_client_profiles(&here, Some(&root))?;
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        let states = zerith_tools::network::load_device_states(&root);
        let warm_tunnels = try_cached_wireguard_tunnels();
        let vpn_profiles = if warm_tunnels.is_some() {
            zerith_tools::network::list_wireguard_profiles(&here, Some(&root))
        } else {
            Vec::new()
        };
        Ok(group_with_state(
            devices,
            clients,
            &Configured,
            &states,
            warm_tunnels.as_deref(),
            &vpn_profiles,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Queries OS WireGuard tunnels asynchronously (with a 15s cache) and returns
/// VPN/network reachability per client without blocking initial inventory load.
#[tauri::command]
pub async fn inventory_vpn_status(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<Vec<ClientVpnEntry>, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let clients = zerith_tools::network::load_client_profiles(&here, Some(&root))?;
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        let tunnels = cached_wireguard_tunnels(force.unwrap_or(false));
        let vpn_profiles = zerith_tools::network::list_wireguard_profiles(&here, Some(&root));
        let groups = group_with_state(
            devices,
            clients,
            &Configured,
            &BTreeMap::new(),
            Some(&tunnels),
            &vpn_profiles,
        );
        Ok(groups
            .into_iter()
            .filter_map(|g| {
                g.vpn_status.map(|vpn_status| ClientVpnEntry {
                    client: g.client,
                    vpn_status,
                })
            })
            .collect())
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
    #[serde(default)]
    pub fallback_access: Vec<zerith_tools::network::AccessEndpoint>,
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
    let parsed_vendor =
        Vendor::parse(&f.vendor).ok_or_else(|| format!("fabricante desconhecido: {}", f.vendor))?;
    let user_trimmed = f.user.trim().to_string();
    let desc = blank_none(f.description);
    let clean_tags: Vec<String> = f
        .tags
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let vendor = if parsed_vendor == Vendor::Generic {
        zerith_tools::network::infer_vendor_from_metadata(
            &name,
            &user_trimmed,
            desc.as_deref(),
            &clean_tags,
        )
        .unwrap_or(Vendor::Generic)
    } else {
        parsed_vendor
    };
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
        snmp_community_ref: existing.and_then(|e| e.snmp_community_ref.clone()),
        identity_file: existing.and_then(|e| e.identity_file.clone()),
        vpn: existing.and_then(|e| e.vpn.clone()),
        serial_port: existing.and_then(|e| e.serial_port.clone()),
        baud_rate: existing.map_or(9600, |e| e.baud_rate),
        name,
        client,
        site: blank_none(f.site),
        host: f.host.trim().to_string(),
        port,
        user: user_trimmed,
        vendor,
        role,
        transport,
        jump_host: blank_none(f.jump_host),
        legacy_ssh: f.legacy_ssh,
        fallback_access: f
            .fallback_access
            .into_iter()
            .filter_map(|ep| ep.normalized())
            .collect(),
        tags: clean_tags,
        description: desc,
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

/// Configures default user, jump host, VPN, and vault password for an entire client.
#[tauri::command]
pub async fn inventory_set_client_defaults(
    state: State<'_, AppState>,
    client: String,
    user: Option<String>,
    jump_host: Option<String>,
    vpn: Option<String>,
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

        let resolved_snmp_ref = existing.as_ref().and_then(|p| p.snmp_community_ref.clone());
        let resolved_vpn = match vpn {
            Some(v) => blank_none(Some(v)),
            None => existing.and_then(|p| p.vpn),
        };
        let profile = zerith_tools::network::ClientProfile {
            name: trimmed,
            user: blank_none(user),
            secret_ref: Some(secret_name),
            snmp_community_ref: resolved_snmp_ref,
            jump_host: blank_none(jump_host),
            vpn: resolved_vpn,
        };
        zerith_tools::network::upsert_client_profile(&root.join("inventory.toml"), profile)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn ssh_jump_probe_args(
    jump: &str,
    target: &str,
    identity_file: Option<&str>,
    has_askpass: bool,
) -> (Vec<String>, String, u16) {
    let (j_user, j_host, j_port) = zerith_tools::network::parse_jump_host_target(jump);
    let jump_dest = match j_user {
        Some(u) if !u.is_empty() => format!("{u}@{j_host}"),
        _ => j_host.clone(),
    };
    let mut args = vec!["-o".into()];
    if has_askpass {
        args.push("NumberOfPasswordPrompts=1".into());
        args.extend(["-o".into(), "ConnectTimeout=4".into()]);
    } else {
        args.push("BatchMode=yes".into());
        args.extend(["-o".into(), "ConnectTimeout=3".into()]);
    }
    args.extend(["-o".into(), "StrictHostKeyChecking=accept-new".into()]);
    if let Some(p) = j_port {
        args.extend(["-p".into(), p.to_string()]);
    }
    if let Some(id_file) = identity_file.map(str::trim).filter(|s| !s.is_empty()) {
        args.extend([
            "-i".into(),
            id_file.to_string(),
            "-o".into(),
            "IdentitiesOnly=yes".into(),
        ]);
    }
    args.extend(["-W".into(), target.to_string(), jump_dest]);
    (args, j_host, j_port.unwrap_or(22))
}

fn clean_probe_banner(raw: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(raw)
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .to_string();
    (!s.is_empty()).then_some(s)
}

fn probe_tcp_direct(
    host: &str,
    port: u16,
    timeout_ms: u64,
    label_prefix: &str,
) -> (Option<bool>, Option<u64>, Option<String>, String) {
    use std::io::Read;
    use std::net::{TcpStream, ToSocketAddrs};

    let addr_str = format!("{host}:{port}");
    let Ok(mut addrs) = addr_str.to_socket_addrs() else {
        return (
            Some(false),
            None,
            None,
            format!("{label_prefix}DNS/endereço inválido: {host}"),
        );
    };
    let Some(sock_addr) = addrs.next() else {
        return (
            Some(false),
            None,
            None,
            format!("{label_prefix}endereço não resolvido: {host}"),
        );
    };

    let t0 = Instant::now();
    match TcpStream::connect_timeout(&sock_addr, Duration::from_millis(timeout_ms)) {
        Ok(mut stream) => {
            let rtt_ms = t0.elapsed().as_millis() as u64;
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            let mut buf = [0u8; 160];
            let banner = stream
                .read(&mut buf)
                .ok()
                .filter(|&n| n > 0)
                .and_then(|n| clean_probe_banner(&buf[..n]));
            let detail = match &banner {
                Some(b) => format!("{label_prefix}TCP {port} ok ({rtt_ms} ms) · {b}"),
                None => format!("{label_prefix}TCP {port} ok ({rtt_ms} ms)"),
            };
            (Some(true), Some(rtt_ms), banner, detail)
        }
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => (
            Some(false),
            None,
            None,
            format!("{label_prefix}host ativo, mas porta {port} recusou conexão"),
        ),
        Err(e) => (
            Some(false),
            None,
            None,
            format!("{label_prefix}{host}:{port} inacessível ({e})"),
        ),
    }
}

fn probe_via_ssh_jump(
    dev: &zerith_tools::network::DeviceEntry,
    jump: &str,
    root: &Path,
    workspace: &Path,
    client_profiles: &[zerith_tools::network::ClientProfile],
) -> DeviceProbeResult {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    let host = dev.host.trim();
    let target = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{}", dev.port)
    } else {
        format!("{host}:{}", dev.port)
    };
    let jump_pw =
        zerith_tools::network::resolve_jump_password(dev, root, client_profiles, workspace);
    let (_, jh, _) = zerith_tools::network::parse_jump_host_target(jump);

    // Pure-Rust SSH jump probe first (eliminates ssh.exe + SSH_ASKPASS on Windows).
    match zerith_tools::network::ssh_native::probe_tcp_via_ssh_jump(
        jump,
        jump_pw.clone(),
        dev.user.trim(),
        dev.identity_file.as_deref(),
        host,
        dev.port,
        Duration::from_millis(if jump_pw.is_some() { 4500 } else { 3000 }),
    ) {
        zerith_tools::network::ssh_native::JumpProbeOutcome::Reachable { rtt_ms, banner } => {
            let detail = match &banner {
                Some(b) => format!("via jump {jh} ok ({rtt_ms} ms) · {b}"),
                None => format!("via jump {jh} ok ({rtt_ms} ms)"),
            };
            return DeviceProbeResult {
                client: dev.client.clone(),
                name: dev.name.clone(),
                host: dev.host.clone(),
                port: dev.port,
                reachable: Some(true),
                rtt_ms: Some(rtt_ms),
                banner,
                detail,
            };
        }
        zerith_tools::network::ssh_native::JumpProbeOutcome::AuthBlocked {
            jump_host,
            jump_port,
            ..
        } => {
            let (jr, jrtt, _, _) = probe_tcp_direct(&jump_host, jump_port, 1000, "");
            if jr == Some(true) {
                return DeviceProbeResult {
                    client: dev.client.clone(),
                    name: dev.name.clone(),
                    host: dev.host.clone(),
                    port: dev.port,
                    reachable: None,
                    rtt_ms: jrtt,
                    banner: None,
                    detail: format!(
                        "salto {jump_host}:{jump_port} online, mas jump exige senha/chave (não confirmado)"
                    ),
                };
            }
            return DeviceProbeResult {
                client: dev.client.clone(),
                name: dev.name.clone(),
                host: dev.host.clone(),
                port: dev.port,
                reachable: Some(false),
                rtt_ms: None,
                banner: None,
                detail: format!("salto {jump_host}:{jump_port} inacessível"),
            };
        }
        zerith_tools::network::ssh_native::JumpProbeOutcome::Unreachable { detail } => {
            return DeviceProbeResult {
                client: dev.client.clone(),
                name: dev.name.clone(),
                host: dev.host.clone(),
                port: dev.port,
                reachable: Some(false),
                rtt_ms: None,
                banner: None,
                detail,
            };
        }
        zerith_tools::network::ssh_native::JumpProbeOutcome::FallbackToOsSsh { .. } => {}
    }

    let askpass = jump_pw
        .as_deref()
        .and_then(|_| zerith_tools::network::AskPassScript::create().ok());
    let (ssh_args, jh, jp) = ssh_jump_probe_args(
        jump,
        &target,
        dev.identity_file.as_deref(),
        askpass.is_some(),
    );

    let mut cmd = Command::new("ssh");
    cmd.args(&ssh_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let (Some(ref script), Some(ref pw)) = (&askpass, &jump_pw) {
        script.apply_env(&mut cmd, pw);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    let t0 = Instant::now();
    let Ok(mut child) = cmd.spawn() else {
        let (jr, _, _, _) = probe_tcp_direct(&jh, jp, 1000, "");
        return DeviceProbeResult {
            client: dev.client.clone(),
            name: dev.name.clone(),
            host: dev.host.clone(),
            port: dev.port,
            reachable: if jr == Some(true) { None } else { Some(false) },
            rtt_ms: None,
            banner: None,
            detail: if jr == Some(true) {
                format!("jump {jh}:{jp} acessível (`ssh` indisponível para testar {host})")
            } else {
                format!("jump {jh}:{jp} inacessível")
            },
        };
    };

    let (tx, rx) = mpsc::channel();
    if let Some(mut stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = [0u8; 160];
            let res = stdout
                .read(&mut buf)
                .ok()
                .filter(|&n| n > 0)
                .map(|n| buf[..n].to_vec());
            let _ = tx.send(res);
        });
    } else {
        let _ = tx.send(None);
    }

    let wait_ms = if askpass.is_some() { 4000 } else { 2200 };
    let got = rx.recv_timeout(Duration::from_millis(wait_ms));
    let out = match got {
        Ok(Some(bytes)) => {
            let rtt_ms = t0.elapsed().as_millis() as u64;
            let _ = child.kill();
            let _ = child.wait();
            let banner = clean_probe_banner(&bytes);
            let detail = match &banner {
                Some(b) => format!("via jump {jh} ok ({rtt_ms} ms) · {b}"),
                None => format!("via jump {jh} ok ({rtt_ms} ms)"),
            };
            DeviceProbeResult {
                client: dev.client.clone(),
                name: dev.name.clone(),
                host: dev.host.clone(),
                port: dev.port,
                reachable: Some(true),
                rtt_ms: Some(rtt_ms),
                banner,
                detail,
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) if child.try_wait().ok().flatten().is_none() => {
            let rtt_ms = t0.elapsed().as_millis() as u64;
            let _ = child.kill();
            let _ = child.wait();
            DeviceProbeResult {
                client: dev.client.clone(),
                name: dev.name.clone(),
                host: dev.host.clone(),
                port: dev.port,
                reachable: Some(true),
                rtt_ms: Some(rtt_ms),
                banner: None,
                detail: format!("via jump {jh} · porta {} aberta ({rtt_ms} ms)", dev.port),
            }
        }
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            let mut err_buf = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut err_buf);
            }
            let low = err_buf.to_ascii_lowercase();
            let auth_blocked = low.contains("permission denied")
                || low.contains("host key verification")
                || low.contains("passphrase")
                || low.contains("publickey")
                || low.contains("keyboard-interactive");
            if auth_blocked {
                let (jr, jrtt, _, _) = probe_tcp_direct(&jh, jp, 1000, "");
                if jr == Some(true) {
                    return DeviceProbeResult {
                        client: dev.client.clone(),
                        name: dev.name.clone(),
                        host: dev.host.clone(),
                        port: dev.port,
                        reachable: None,
                        rtt_ms: jrtt,
                        banner: None,
                        detail: format!(
                            "salto {jh}:{jp} online, mas jump exige senha/chave (não confirmado)"
                        ),
                    };
                }
                return DeviceProbeResult {
                    client: dev.client.clone(),
                    name: dev.name.clone(),
                    host: dev.host.clone(),
                    port: dev.port,
                    reachable: Some(false),
                    rtt_ms: None,
                    banner: None,
                    detail: format!("salto {jh}:{jp} inacessível"),
                };
            }
            let snippet = err_buf
                .lines()
                .find(|l| !l.trim().is_empty())
                .map(str::trim)
                .unwrap_or("falha via salto");
            DeviceProbeResult {
                client: dev.client.clone(),
                name: dev.name.clone(),
                host: dev.host.clone(),
                port: dev.port,
                reachable: Some(false),
                rtt_ms: None,
                banner: None,
                detail: format!("via jump {jh}: {host}:{} inacessível ({snippet})", dev.port),
            }
        }
    };
    drop(askpass);
    out
}

fn probe_single_endpoint(
    dev: &zerith_tools::network::DeviceEntry,
    root: &Path,
    workspace: &Path,
    client_profiles: &[zerith_tools::network::ClientProfile],
) -> DeviceProbeResult {
    if dev.transport == zerith_tools::network::DeviceTransport::Serial {
        return DeviceProbeResult {
            client: dev.client.clone(),
            name: dev.name.clone(),
            host: dev.host.clone(),
            port: dev.port,
            reachable: None,
            rtt_ms: None,
            banner: None,
            detail: "serial (não testável via TCP)".into(),
        };
    }

    if let Some(jump) = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return probe_via_ssh_jump(dev, jump, root, workspace, client_profiles);
    }

    let (reachable, rtt_ms, banner, detail) = probe_tcp_direct(&dev.host, dev.port, 1200, "");
    DeviceProbeResult {
        client: dev.client.clone(),
        name: dev.name.clone(),
        host: dev.host.clone(),
        port: dev.port,
        reachable,
        rtt_ms,
        banner,
        detail,
    }
}

fn probe_device_sync(
    dev: &zerith_tools::network::DeviceEntry,
    root: &Path,
    workspace: &Path,
    client_profiles: &[zerith_tools::network::ClientProfile],
) -> DeviceProbeResult {
    let candidates = dev.access_candidates();
    let mut primary_res: Option<DeviceProbeResult> = None;
    for (idx, (fb_label, cand)) in candidates.into_iter().enumerate() {
        let mut res = probe_single_endpoint(&cand, root, workspace, client_profiles);
        if idx == 0 {
            if res.reachable != Some(false) {
                return res;
            }
            primary_res = Some(res);
            continue;
        }
        if res.reachable == Some(true) {
            let via = fb_label.unwrap_or_else(|| format!("{}:{}", cand.host, cand.port));
            res.detail = format!(
                "fallback {via} ok{} · primário {}:{} offline",
                res.rtt_ms.map(|m| format!(" ({m} ms)")).unwrap_or_default(),
                dev.host,
                dev.port
            );
            return res;
        }
    }
    primary_res.unwrap_or_else(|| probe_single_endpoint(dev, root, workspace, client_profiles))
}

/// Tests TCP/SSH reachability for one device (`name` + optional `client`),
/// all devices of a client, or the whole inventory. Streams `"inventory:probe"`
/// events as each host resolves and persists observations in a single batch write.
#[tauri::command]
pub async fn inventory_test(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    client: Option<String>,
    name: Option<String>,
) -> Result<Vec<DeviceProbeResult>, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        let client_profiles =
            zerith_tools::network::load_client_profiles(&here, Some(&root)).unwrap_or_default();
        let lower = |s: Option<&str>| s.map(|v| v.trim().to_ascii_lowercase());
        let c_want = lower(client.as_deref());
        let n_want = lower(name.as_deref());
        let targets: Vec<_> = devices
            .into_iter()
            .filter(|d| {
                let client_ok = c_want.as_ref().is_none_or(|cw| {
                    d.client
                        .as_deref()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .as_ref()
                        == Some(cw)
                });
                let name_ok = n_want
                    .as_ref()
                    .is_none_or(|nw| d.name.trim().to_ascii_lowercase() == *nw);
                client_ok && name_ok
            })
            .collect();
        if targets.is_empty() {
            return Ok(Vec::new());
        }

        let mut results = Vec::with_capacity(targets.len());
        let mut obs_batch = Vec::with_capacity(targets.len());
        for chunk in targets.chunks(32) {
            let batch: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|dev| {
                        let app_ref = &app;
                        let root_ref = &root;
                        let here_ref = &here;
                        let prof_ref = &client_profiles;
                        scope.spawn(move || {
                            let res = probe_device_sync(dev, root_ref, here_ref, prof_ref);
                            let _ = app_ref.emit("inventory:probe", &res);
                            (dev, res)
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for (dev, res) in batch {
                let os = res
                    .banner
                    .as_deref()
                    .and_then(|b| zerith_tools::network::extract_os_from_output(b, Some(b)));
                let hn = res.banner.as_deref().and_then(|b| {
                    zerith_tools::network::extract_hostname_from_output(b, dev.vendor)
                });
                obs_batch.push((
                    dev.composite_key(),
                    zerith_tools::network::DeviceObservation {
                        observed_hostname: hn,
                        detected_os: os,
                        last_reachable: res.reachable,
                        last_rtt_ms: res.rtt_ms,
                        last_detail: Some(res.detail.clone()),
                    },
                ));
                results.push(res);
            }
        }
        zerith_tools::network::record_device_observations_batch(&root, &obs_batch);
        Ok(results)
    })
    .await
    .map_err(|e| e.to_string())?
}

static LIVE_SUMMARY_CANCEL: OnceLock<Mutex<Option<zerith_providers::Cancel>>> = OnceLock::new();

fn next_live_summary_cancel() -> zerith_providers::Cancel {
    let cancel = zerith_providers::Cancel::default();
    let lock = LIVE_SUMMARY_CANCEL.get_or_init(Default::default);
    if let Ok(mut guard) = lock.lock() {
        if let Some(prev) = guard.replace(cancel.clone()) {
            prev.cancel();
        }
    }
    cancel
}

/// Collects an ephemeral real-time operational summary (SNMPv2c + read-only SSH/Telnet)
/// for one inventory device. Cancels any previous in-flight live request and never
/// persists metrics to disk.
#[tauri::command]
pub async fn inventory_live_summary(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<zerith_tools::network::DeviceLiveSummary, String> {
    let cancel = next_live_summary_cancel();
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let (here, dev, client_prof) = load_device_ctx(&root, client.as_deref(), &name)?;
        Ok(zerith_tools::network::collect_device_live_summary(
            &dev,
            client_prof.as_ref(),
            &here,
            &cancel,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn load_device_ctx(
    root: &std::path::Path,
    client: Option<&str>,
    name: &str,
) -> Result<
    (
        std::path::PathBuf,
        zerith_tools::network::DeviceEntry,
        Option<zerith_tools::network::ClientProfile>,
    ),
    String,
> {
    let here = std::env::current_dir().unwrap_or_else(|_| root.to_path_buf());
    let clients = zerith_tools::network::load_client_profiles(&here, Some(root))?;
    let devices = zerith_tools::network::load_inventory(&here, Some(root))?;
    let dev = zerith_tools::network::find_inventory_device(&devices, name, client)?;
    let client_prof = dev.client.as_deref().and_then(|cn| {
        clients
            .iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(cn.trim()))
            .cloned()
    });
    Ok((here, dev, client_prof))
}

fn summarize_logs_with_ai(
    root: &std::path::Path,
    dev_name: &str,
    vendor: &str,
    raw_excerpt: &str,
) -> Result<(String, String), String> {
    let paths = zerith_core::Paths::with_root(root);
    let dir = crate::turn::last_workspace(&paths.db());
    let cfg = zerith_core::Settings::load(&paths, Some(&dir)).settings;
    let fallback = crate::wire::configured_providers_from(&cfg, root)
        .into_iter()
        .next()
        .unwrap_or_else(zerith_providers::ProviderConfig::from_env);

    let wanted = cfg
        .routing
        .main_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            cfg.model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            fallback
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("");

    let (gw, _) = zerith_runtime::resolve_gateway(&cfg, wanted, &fallback);
    let mut last_err: Option<String> = None;
    let cancel = zerith_providers::Cancel::default();
    let system = "Você é um engenheiro NOC sênior especialista em provedores (Cisco IOS/XE/NX-OS, Huawei VRP, MikroTik RouterOS, Juniper, OLT, Linux). Analise os logs recentes em português do Brasil de forma objetiva e direta. Responda exatamente nesta estrutura curta:\n- Estado geral: NORMAL, ATENÇÃO ou CRÍTICO\n- Resumo: 2 a 3 frases explicando o que está acontecendo agora\n- Achados principais: até 4 bullets curtos com horários/interfaces/peers quando existirem\n- Próximo passo seguro: 1 comando ou checagem somente leitura recomendada.";
    let prompt = format!("Equipamento: {dev_name} (plataforma: {vendor})\n\nÚltimos logs coletados:\n```\n{raw_excerpt}\n```");

    for cand in gw.candidates.into_iter().take(3) {
        let model_name = if !cand.model.trim().is_empty() {
            cand.model
        } else {
            cand.config.default_model.clone().unwrap_or_default()
        };
        if model_name.trim().is_empty() {
            continue;
        }
        let client = match zerith_providers::Client::new(cand.config) {
            Ok(c) => c,
            Err(e) => {
                last_err = Some(zerith_providers::explain::headline(&e));
                continue;
            }
        };
        let req = zerith_providers::ChatRequest::new(
            &model_name,
            vec![
                zerith_providers::ChatMessage::system(system),
                zerith_providers::ChatMessage::user(prompt.clone()),
            ],
        )
        .max_tokens(700)
        .temperature(0.2);

        match client.complete(&req, &cancel) {
            Ok(comp) => {
                let text = comp.text.trim().to_string();
                if !text.is_empty() {
                    return Ok((text, model_name));
                }
            }
            Err(e) => {
                last_err = Some(zerith_providers::explain::headline(&e));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        "Nenhum provedor/modelo de IA configurado para resumir os logs.".to_string()
    }))
}

#[derive(Serialize, Debug, Clone)]
pub struct PathProbeResult {
    pub index: usize,
    pub is_primary: bool,
    pub label: String,
    pub host: String,
    pub port: u16,
    pub transport: String,
    pub jump_host: Option<String>,
    pub reachable: Option<bool>,
    pub rtt_ms: Option<u64>,
    pub detail: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct ClientFleetCheck {
    pub client: Option<String>,
    pub total: usize,
    pub online: usize,
    pub elapsed_ms: u64,
    pub snapshots: Vec<zerith_tools::network::FleetDeviceSnapshot>,
}

/// Collects recent router/switch logs in RAM and summarizes them with the active AI model
/// (plus local heuristic signals even if no AI provider is configured).
#[tauri::command]
pub async fn inventory_device_logs(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
    with_ai: Option<bool>,
) -> Result<zerith_tools::network::DeviceLogsResult, String> {
    let root = state.root().to_path_buf();
    let cancel = zerith_providers::Cancel::default();
    tauri::async_runtime::spawn_blocking(move || {
        let (here, dev, client_prof) = load_device_ctx(&root, client.as_deref(), &name)?;
        let mut res =
            zerith_tools::network::collect_device_logs(&dev, client_prof.as_ref(), &here, &cancel)?;
        if with_ai.unwrap_or(true) && !res.lines.is_empty() {
            match summarize_logs_with_ai(&root, &dev.name, &res.vendor, &res.raw_excerpt) {
                Ok((summary, model)) => {
                    res.ai_summary = Some(summary);
                    res.ai_model = Some(model);
                }
                Err(e) => {
                    res.ai_error = Some(e);
                }
            }
        }
        Ok(res)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Collects live PPPoE / subscriber session counts from a router or BNG.
#[tauri::command]
pub async fn inventory_device_pppoe(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<zerith_tools::network::DevicePppoeResult, String> {
    let root = state.root().to_path_buf();
    let cancel = zerith_providers::Cancel::default();
    tauri::async_runtime::spawn_blocking(move || {
        let (here, dev, client_prof) = load_device_ctx(&root, client.as_deref(), &name)?;
        zerith_tools::network::collect_device_pppoe(&dev, client_prof.as_ref(), &here, &cancel)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Runs a bounded read-only traceroute from inside the equipment to `target`.
#[tauri::command]
pub async fn inventory_device_traceroute(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
    target: String,
) -> Result<zerith_tools::network::DeviceTracerouteResult, String> {
    let root = state.root().to_path_buf();
    let cancel = zerith_providers::Cancel::default();
    tauri::async_runtime::spawn_blocking(move || {
        let (here, dev, client_prof) = load_device_ctx(&root, client.as_deref(), &name)?;
        zerith_tools::network::collect_device_traceroute(
            &dev,
            client_prof.as_ref(),
            &target,
            &here,
            &cancel,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Discovers CDP / LLDP / MNDP neighbors from the device for topology jump/onboarding.
#[tauri::command]
pub async fn inventory_device_neighbors(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<zerith_tools::network::DeviceNeighborsResult, String> {
    let root = state.root().to_path_buf();
    let cancel = zerith_providers::Cancel::default();
    tauri::async_runtime::spawn_blocking(move || {
        let (here, dev, client_prof) = load_device_ctx(&root, client.as_deref(), &name)?;
        zerith_tools::network::collect_device_neighbors(&dev, client_prof.as_ref(), &here, &cancel)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Captures an immediate configuration backup under the configured backups root (`<client>/<device>/`).
#[tauri::command]
pub async fn inventory_device_backup(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<zerith_tools::network::DeviceBackupResult, String> {
    let root = state.root().to_path_buf();
    let cancel = zerith_providers::Cancel::default();
    tauri::async_runtime::spawn_blocking(move || {
        let (here, dev, client_prof) = load_device_ctx(&root, client.as_deref(), &name)?;
        let (_, backups_root, _, _) = resolve_backups_root(&root);
        zerith_tools::network::backup_device_now(
            &dev,
            client_prof.as_ref(),
            &backups_root,
            &here,
            &cancel,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Compares the running config right now against the latest saved backup without writing to disk.
#[tauri::command]
pub async fn inventory_device_diff(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<zerith_tools::network::DeviceBackupDiffResult, String> {
    let root = state.root().to_path_buf();
    let cancel = zerith_providers::Cancel::default();
    tauri::async_runtime::spawn_blocking(move || {
        let (here, dev, client_prof) = load_device_ctx(&root, client.as_deref(), &name)?;
        let (_, backups_root, _, _) = resolve_backups_root(&root);
        zerith_tools::network::diff_device_against_last_backup(
            &dev,
            client_prof.as_ref(),
            &backups_root,
            &here,
            &cancel,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

const BACKUP_OUTDATED_SECS: i64 = 7 * 86_400;
const MAX_BACKUP_READ_BYTES: usize = 512 * 1024;

#[derive(Serialize, Debug, Clone)]
pub struct BackupSnapshotInfo {
    pub filename: String,
    pub full_path: String,
    pub modified_unix: i64,
    pub bytes: u64,
    pub line_count: usize,
    pub is_latest: bool,
}

#[derive(Serialize, Debug, Clone)]
pub struct DeviceBackupOverview {
    pub client: Option<String>,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub vendor: String,
    pub role: String,
    pub backup_dir: String,
    pub latest_path: Option<String>,
    pub has_backup: bool,
    pub outdated: bool,
    pub latest_modified_unix: Option<i64>,
    pub latest_bytes: u64,
    pub latest_lines: usize,
    pub snapshot_count: usize,
    pub total_bytes: u64,
    pub snapshots: Vec<BackupSnapshotInfo>,
}

#[derive(Serialize, Debug, Clone)]
pub struct ClientBackupsGroup {
    pub client: Option<String>,
    pub display_name: String,
    pub client_dir: String,
    pub total_devices: usize,
    pub backed_up_devices: usize,
    pub outdated_devices: usize,
    pub total_snapshots: usize,
    pub total_bytes: u64,
    pub latest_modified_unix: Option<i64>,
    pub devices: Vec<DeviceBackupOverview>,
}

#[derive(Serialize, Debug, Clone)]
pub struct OrphanBackupEntry {
    pub client_folder: String,
    pub device_folder: String,
    pub backup_dir: String,
    pub latest_path: Option<String>,
    pub latest_modified_unix: Option<i64>,
    pub snapshot_count: usize,
    pub total_bytes: u64,
    pub snapshots: Vec<BackupSnapshotInfo>,
}

#[derive(Serialize, Debug, Clone)]
pub struct BackupsOverview {
    pub configured_root: String,
    pub resolved_root: String,
    pub is_custom_dir: bool,
    pub is_linked: bool,
    pub total_devices: usize,
    pub backed_up_devices: usize,
    pub outdated_devices: usize,
    pub total_snapshots: usize,
    pub total_bytes: u64,
    pub latest_backup_unix: Option<i64>,
    pub clients: Vec<ClientBackupsGroup>,
    pub unmatched: Vec<OrphanBackupEntry>,
}

#[derive(Serialize, Debug, Clone)]
pub struct BackupFileContent {
    pub filename: String,
    pub path: String,
    pub bytes: u64,
    pub line_count: usize,
    pub modified_unix: Option<i64>,
    pub truncated: bool,
    pub content: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct BackupFilesDiff {
    pub older_name: String,
    pub newer_name: String,
    pub changed: bool,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff_text: String,
}

fn strip_windows_verbatim_prefix(p: std::path::PathBuf) -> std::path::PathBuf {
    let raw = p.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        std::path::PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(rest)
    } else {
        p
    }
}

fn canonicalize_flexible(path: &std::path::Path) -> std::path::PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return strip_windows_verbatim_prefix(canon);
    }
    let mut missing = Vec::new();
    let mut cur = path.to_path_buf();
    while !cur.exists() {
        let Some(name) = cur.file_name().map(std::ffi::OsStr::to_os_string) else {
            break;
        };
        missing.push(name);
        if !cur.pop() {
            break;
        }
    }
    let mut base = std::fs::canonicalize(&cur)
        .map(strip_windows_verbatim_prefix)
        .unwrap_or(cur);
    for seg in missing.into_iter().rev() {
        base.push(seg);
    }
    base
}

fn resolve_backups_root(
    root: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf, bool, bool) {
    let cfg = crate::wire::load(root);
    let configured = cfg.network.resolve_backups_dir(root);
    let is_custom = cfg
        .network
        .backups_dir
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let resolved = canonicalize_flexible(&configured);
    let cfg_cmp = configured.to_string_lossy().replace('/', "\\");
    let res_cmp = resolved.to_string_lossy().replace('/', "\\");
    let meta_link = std::fs::symlink_metadata(&configured)
        .is_ok_and(|m| m.file_type().is_symlink() || !cfg_cmp.eq_ignore_ascii_case(&res_cmp));
    (configured, resolved, is_custom, meta_link)
}

fn modified_unix_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn count_file_lines_fast(path: &std::path::Path, bytes: u64) -> usize {
    if bytes == 0 || bytes > 8 * 1024 * 1024 {
        return 0;
    }
    let Ok(raw) = std::fs::read(path) else {
        return 0;
    };
    if raw.iter().take(2048).any(|&b| b == 0) {
        return 0;
    }
    String::from_utf8_lossy(&raw).lines().count()
}

fn is_ignored_backup_entry(name_low: &str) -> bool {
    matches!(name_low, "desktop.ini" | "thumbs.db" | ".ds_store")
}

struct DirBackupSummary {
    latest_path: Option<String>,
    latest_modified_unix: Option<i64>,
    latest_bytes: u64,
    latest_lines: usize,
    snapshot_count: usize,
    total_bytes: u64,
    snapshots: Vec<BackupSnapshotInfo>,
}

fn inspect_backup_dir(dir: &std::path::Path) -> DirBackupSummary {
    let mut empty = DirBackupSummary {
        latest_path: None,
        latest_modified_unix: None,
        latest_bytes: 0,
        latest_lines: 0,
        snapshot_count: 0,
        total_bytes: 0,
        snapshots: Vec::new(),
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return empty;
    };

    let mut latest_file: Option<BackupSnapshotInfo> = None;
    let mut versioned: Vec<BackupSnapshotInfo> = Vec::new();
    let mut total_bytes: u64 = 0;

    for ent in rd.flatten() {
        let path = ent.path();
        let Ok(meta) = ent.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let filename = ent.file_name().to_string_lossy().to_string();
        let low = filename.to_ascii_lowercase();
        if is_ignored_backup_entry(&low) {
            continue;
        }
        let bytes = meta.len();
        total_bytes = total_bytes.saturating_add(bytes);
        if low == "previous.cfg" {
            continue;
        }
        let info = BackupSnapshotInfo {
            filename: filename.clone(),
            full_path: path.display().to_string(),
            modified_unix: modified_unix_secs(&meta),
            bytes,
            line_count: count_file_lines_fast(&path, bytes),
            is_latest: low == "latest.cfg",
        };
        if low == "latest.cfg" {
            latest_file = Some(info);
        } else {
            versioned.push(info);
        }
    }

    versioned.sort_by(|a, b| {
        b.modified_unix
            .cmp(&a.modified_unix)
            .then_with(|| b.filename.cmp(&a.filename))
    });

    let effective_latest = latest_file.as_ref().or_else(|| versioned.first());
    if let Some(lat) = effective_latest {
        empty.latest_path = Some(lat.full_path.clone());
        empty.latest_modified_unix = Some(lat.modified_unix);
        empty.latest_bytes = lat.bytes;
        empty.latest_lines = lat.line_count;
    }

    let snapshots = if versioned.is_empty() {
        latest_file.into_iter().collect()
    } else {
        versioned
    };
    empty.snapshot_count = snapshots.len();
    empty.total_bytes = total_bytes;
    empty.snapshots = snapshots;
    empty
}

fn scan_disk_backup_dirs(
    resolved_root: &std::path::Path,
) -> HashMap<(String, String), (String, String, std::path::PathBuf)> {
    let mut map = HashMap::new();
    let Ok(clients_rd) = std::fs::read_dir(resolved_root) else {
        return map;
    };
    for c_ent in clients_rd.flatten() {
        let c_path = c_ent.path();
        if !c_path.is_dir() {
            continue;
        }
        let c_name = c_ent.file_name().to_string_lossy().to_string();
        let Ok(devs_rd) = std::fs::read_dir(&c_path) else {
            continue;
        };
        for d_ent in devs_rd.flatten() {
            let d_path = d_ent.path();
            if !d_path.is_dir() {
                continue;
            }
            let d_name = d_ent.file_name().to_string_lossy().to_string();
            map.insert(
                (c_name.to_ascii_lowercase(), d_name.to_ascii_lowercase()),
                (c_name.clone(), d_name, d_path),
            );
        }
    }
    map
}

pub(crate) fn build_backups_overview(root: &std::path::Path) -> Result<BackupsOverview, String> {
    let here = std::env::current_dir().unwrap_or_else(|_| root.to_path_buf());
    let devices = zerith_tools::network::load_inventory(&here, Some(root))?;
    let (configured, resolved, is_custom_dir, is_linked) = resolve_backups_root(root);
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    let disk_dirs = scan_disk_backup_dirs(&resolved);
    let mut matched_keys: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    let mut buckets: Vec<(Option<String>, String, Vec<DeviceBackupOverview>)> = Vec::new();

    for dev in devices {
        let client_san = zerith_tools::network::sanitize_path_component(
            dev.client.as_deref().unwrap_or("geral"),
        );
        let dev_san = zerith_tools::network::sanitize_path_component(&dev.name);
        let lookup_key = (
            client_san.to_ascii_lowercase(),
            dev_san.to_ascii_lowercase(),
        );
        let exact_dir = zerith_tools::network::device_backup_dir(&resolved, &dev);
        let actual_dir = if exact_dir.is_dir() {
            matched_keys.insert(lookup_key);
            exact_dir
        } else if let Some((_, _, found_dir)) = disk_dirs.get(&lookup_key) {
            matched_keys.insert(lookup_key);
            found_dir.clone()
        } else {
            exact_dir
        };

        let summary = inspect_backup_dir(&actual_dir);
        let has_backup = summary.latest_path.is_some();
        let outdated = summary
            .latest_modified_unix
            .is_some_and(|ts| ts > 0 && now_unix.saturating_sub(ts) > BACKUP_OUTDATED_SECS);
        let row = DeviceBackupOverview {
            client: dev.client.clone(),
            name: dev.name.clone(),
            host: dev.host.clone(),
            port: dev.port,
            vendor: dev.vendor.as_str().to_string(),
            role: dev.role.as_str().to_string(),
            backup_dir: actual_dir.display().to_string(),
            latest_path: summary.latest_path,
            has_backup,
            outdated,
            latest_modified_unix: summary.latest_modified_unix,
            latest_bytes: summary.latest_bytes,
            latest_lines: summary.latest_lines,
            snapshot_count: summary.snapshot_count,
            total_bytes: summary.total_bytes,
            snapshots: summary.snapshots,
        };

        let client_key = dev.client.as_deref().map(str::to_lowercase);
        let display = dev
            .client
            .clone()
            .unwrap_or_else(|| "Sem cliente".to_string());
        match buckets
            .iter_mut()
            .find(|(c, _, _)| c.as_deref().map(str::to_lowercase) == client_key)
        {
            Some((_, _, list)) => list.push(row),
            None => buckets.push((dev.client, display, vec![row])),
        }
    }

    let mut total_devices = 0usize;
    let mut backed_up_devices = 0usize;
    let mut outdated_devices = 0usize;
    let mut total_snapshots = 0usize;
    let mut total_bytes = 0u64;
    let mut latest_backup_unix: Option<i64> = None;

    let mut clients: Vec<ClientBackupsGroup> = buckets
        .into_iter()
        .map(|(client, display_name, mut devs)| {
            devs.sort_by(|a, b| {
                b.has_backup
                    .cmp(&a.has_backup)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            let c_san = zerith_tools::network::sanitize_path_component(
                client.as_deref().unwrap_or("geral"),
            );
            let client_dir_path = disk_dirs
                .iter()
                .find(|((ck, _), _)| ck == &c_san.to_ascii_lowercase())
                .and_then(|(_, (_, _, p))| p.parent().map(std::path::Path::to_path_buf))
                .unwrap_or_else(|| resolved.join(c_san));

            let c_total = devs.len();
            let c_backed = devs.iter().filter(|d| d.has_backup).count();
            let c_outdated = devs.iter().filter(|d| d.outdated).count();
            let c_snaps: usize = devs.iter().map(|d| d.snapshot_count).sum();
            let c_bytes: u64 = devs.iter().map(|d| d.total_bytes).sum();
            let c_latest = devs.iter().filter_map(|d| d.latest_modified_unix).max();

            total_devices += c_total;
            backed_up_devices += c_backed;
            outdated_devices += c_outdated;
            total_snapshots += c_snaps;
            total_bytes = total_bytes.saturating_add(c_bytes);
            if let Some(ts) = c_latest {
                latest_backup_unix = Some(latest_backup_unix.map_or(ts, |cur| cur.max(ts)));
            }

            ClientBackupsGroup {
                client,
                display_name,
                client_dir: client_dir_path.display().to_string(),
                total_devices: c_total,
                backed_up_devices: c_backed,
                outdated_devices: c_outdated,
                total_snapshots: c_snaps,
                total_bytes: c_bytes,
                latest_modified_unix: c_latest,
                devices: devs,
            }
        })
        .collect();

    clients.sort_by(|a, b| match (&a.client, &b.client) {
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        _ => a
            .display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase()),
    });

    let mut unmatched: Vec<OrphanBackupEntry> = disk_dirs
        .into_iter()
        .filter(|(k, _)| !matched_keys.contains(k))
        .filter_map(|(_, (client_folder, device_folder, dir_path))| {
            let summary = inspect_backup_dir(&dir_path);
            if summary.snapshot_count == 0 && summary.latest_path.is_none() {
                return None;
            }
            total_snapshots += summary.snapshot_count;
            total_bytes = total_bytes.saturating_add(summary.total_bytes);
            if let Some(ts) = summary.latest_modified_unix {
                latest_backup_unix = Some(latest_backup_unix.map_or(ts, |cur| cur.max(ts)));
            }
            Some(OrphanBackupEntry {
                client_folder,
                device_folder,
                backup_dir: dir_path.display().to_string(),
                latest_path: summary.latest_path,
                latest_modified_unix: summary.latest_modified_unix,
                snapshot_count: summary.snapshot_count,
                total_bytes: summary.total_bytes,
                snapshots: summary.snapshots,
            })
        })
        .collect();

    unmatched.sort_by(|a, b| {
        a.client_folder
            .to_lowercase()
            .cmp(&b.client_folder.to_lowercase())
            .then_with(|| {
                a.device_folder
                    .to_lowercase()
                    .cmp(&b.device_folder.to_lowercase())
            })
    });

    Ok(BackupsOverview {
        configured_root: configured.display().to_string(),
        resolved_root: resolved.display().to_string(),
        is_custom_dir,
        is_linked,
        total_devices,
        backed_up_devices,
        outdated_devices,
        total_snapshots,
        total_bytes,
        latest_backup_unix,
        clients,
        unmatched,
    })
}

fn ensure_under_backups_root(
    root: &std::path::Path,
    target: &std::path::Path,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let (_, resolved_root, _, _) = resolve_backups_root(root);
    let _ = std::fs::create_dir_all(&resolved_root);
    let canon_root = std::fs::canonicalize(&resolved_root)
        .map(strip_windows_verbatim_prefix)
        .unwrap_or(resolved_root);
    let canon_target = canonicalize_flexible(target);
    if !canon_target.starts_with(&canon_root) {
        return Err("Só é permitido acessar arquivos dentro da pasta de backups.".into());
    }
    Ok((canon_root, canon_target))
}

/// Lists all inventory devices with their saved backup locations and versions.
#[tauri::command]
pub async fn inventory_backups_overview(
    state: State<'_, AppState>,
) -> Result<BackupsOverview, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || build_backups_overview(&root))
        .await
        .map_err(|e| e.to_string())?
}

/// Updates `[network].backups_dir` in user `settings.toml` (`None` restores default).
#[tauri::command]
pub async fn inventory_backup_set_dir(
    state: State<'_, AppState>,
    dir: Option<String>,
) -> Result<BackupsOverview, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let cleaned = dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(std::string::ToString::to_string);
        if let Some(ref custom) = cleaned {
            std::fs::create_dir_all(custom)
                .map_err(|e| format!("Não foi possível usar a pasta `{custom}`: {e}"))?;
        }
        zerith_core::Settings::save_user(&zerith_core::Paths::with_root(&root), |s| {
            s.network.backups_dir = cleaned;
        })
        .map_err(|e| e.to_string())?;
        build_backups_overview(&root)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Opens the backups root or a specific backup folder inside Explorer/Finder.
#[tauri::command]
pub async fn inventory_backup_reveal(
    state: State<'_, AppState>,
    path: Option<String>,
) -> Result<(), String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let (_, resolved_root, _, _) = resolve_backups_root(&root);
        std::fs::create_dir_all(&resolved_root)
            .map_err(|e| format!("Falha ao preparar pasta de backups: {e}"))?;
        let target = match path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => std::path::PathBuf::from(p),
            None => resolved_root,
        };
        let (canon_root, mut canon_target) = ensure_under_backups_root(&root, &target)?;
        if canon_target.is_file() {
            if let Some(parent) = canon_target.parent() {
                canon_target = parent.to_path_buf();
            }
        }
        while !canon_target.exists() && canon_target != canon_root {
            if !canon_target.pop() {
                break;
            }
        }
        if !canon_target.starts_with(&canon_root) || !canon_target.exists() {
            canon_target = canon_root;
        }
        let native: std::path::PathBuf = canon_target.components().collect();
        crate::wire::reveal(&native)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Reads the contents of one saved backup file under the backups root.
#[tauri::command]
pub async fn inventory_backup_read(
    state: State<'_, AppState>,
    path: String,
) -> Result<BackupFileContent, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let (_, canon_target) = ensure_under_backups_root(&root, std::path::Path::new(&path))?;
        let meta = std::fs::metadata(&canon_target)
            .map_err(|e| format!("Arquivo não encontrado: {e}"))?;
        if !meta.is_file() {
            return Err("O caminho selecionado não é um arquivo de backup.".into());
        }
        let filename = canon_target
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let bytes = meta.len();
        let modified_unix = Some(modified_unix_secs(&meta));
        let raw =
            std::fs::read(&canon_target).map_err(|e| format!("Falha ao ler arquivo: {e}"))?;
        if raw.iter().take(4096).any(|&b| b == 0) {
            return Ok(BackupFileContent {
                filename,
                path: canon_target.display().to_string(),
                bytes,
                line_count: 0,
                modified_unix,
                truncated: false,
                content:
                    "[Arquivo binário (ex.: .backup do MikroTik). Use \"Abrir pasta\" para acessá-lo no Explorer.]"
                        .into(),
            });
        }
        let truncated = raw.len() > MAX_BACKUP_READ_BYTES;
        let slice = if truncated {
            &raw[..MAX_BACKUP_READ_BYTES]
        } else {
            &raw[..]
        };
        let content = String::from_utf8_lossy(slice).into_owned();
        let line_count = content.lines().count();
        Ok(BackupFileContent {
            filename,
            path: canon_target.display().to_string(),
            bytes,
            line_count,
            modified_unix,
            truncated,
            content,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Compares two saved backup snapshots offline using the hierarchical network diff.
#[tauri::command]
pub async fn inventory_backup_compare(
    state: State<'_, AppState>,
    older_path: String,
    newer_path: String,
    vendor: Option<String>,
) -> Result<BackupFilesDiff, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let (_, older) = ensure_under_backups_root(&root, std::path::Path::new(&older_path))?;
        let (_, newer) = ensure_under_backups_root(&root, std::path::Path::new(&newer_path))?;
        if !older.is_file() || !newer.is_file() {
            return Err("Ambos os arquivos selecionados precisam existir para comparar.".into());
        }
        let older_txt = std::fs::read_to_string(&older)
            .map_err(|e| format!("Falha ao ler versão anterior: {e}"))?;
        let newer_txt = std::fs::read_to_string(&newer)
            .map_err(|e| format!("Falha ao ler versão nova: {e}"))?;
        let v = vendor
            .as_deref()
            .and_then(zerith_tools::network::Vendor::parse);
        let diff_text =
            zerith_tools::network::compute_hierarchical_net_diff(&older_txt, &newer_txt, v, true);
        let added_lines = diff_text
            .lines()
            .filter(|l| l.trim_start().starts_with("+ "))
            .count();
        let removed_lines = diff_text
            .lines()
            .filter(|l| l.trim_start().starts_with("- "))
            .count();
        Ok(BackupFilesDiff {
            older_name: older
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            newer_name: newer
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            changed: added_lines > 0 || removed_lines > 0,
            added_lines,
            removed_lines,
            diff_text,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Probes primary and every `fallback_access` endpoint for one device in parallel.
#[tauri::command]
pub async fn inventory_probe_paths(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<Vec<PathProbeResult>, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let client_profiles =
            zerith_tools::network::load_client_profiles(&here, Some(&root)).unwrap_or_default();
        let (_, dev, _) = load_device_ctx(&root, client.as_deref(), &name)?;
        let mut targets: Vec<(usize, bool, String, zerith_tools::network::DeviceEntry)> =
            Vec::with_capacity(1 + dev.fallback_access.len());
        targets.push((0, true, "Primário".into(), dev.clone()));
        for (fb_idx, ep) in dev.fallback_access.iter().enumerate() {
            if let Some(norm) = ep.normalized() {
                let lbl = norm
                    .label
                    .clone()
                    .unwrap_or_else(|| format!("Fallback #{}", fb_idx + 1));
                let cand = dev.with_endpoint(&norm);
                targets.push((fb_idx + 1, false, lbl, cand));
            }
        }
        let mut results: Vec<PathProbeResult> = std::thread::scope(|scope| {
            let handles: Vec<_> = targets
                .iter()
                .map(|(index, is_primary, label, cand)| {
                    let root_ref = &root;
                    let here_ref = &here;
                    let prof_ref = &client_profiles;
                    scope.spawn(move || {
                        let p = probe_single_endpoint(cand, root_ref, here_ref, prof_ref);
                        PathProbeResult {
                            index: *index,
                            is_primary: *is_primary,
                            label: label.clone(),
                            host: cand.host.clone(),
                            port: cand.port,
                            transport: cand.transport.as_str().to_string(),
                            jump_host: cand.jump_host.clone(),
                            reachable: p.reachable,
                            rtt_ms: p.rtt_ms,
                            detail: p.detail,
                        }
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        results.sort_by_key(|r| r.index);
        Ok(results)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Promotes `fallback_access[fallback_index]` to primary endpoint and moves the
/// previous primary into `fallback_access`.
#[tauri::command]
pub async fn inventory_promote_fallback(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
    fallback_index: usize,
) -> Result<(), String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let (_, mut dev, _) = load_device_ctx(&root, client.as_deref(), &name)?;
        if fallback_index >= dev.fallback_access.len() {
            return Err("Índice de fallback inválido.".into());
        }
        let chosen = dev.fallback_access.remove(fallback_index);
        let old_primary = zerith_tools::network::AccessEndpoint {
            host: dev.host.clone(),
            port: (dev.port > 0).then_some(dev.port),
            transport: Some(dev.transport),
            user: (!dev.user.trim().is_empty()).then(|| dev.user.clone()),
            jump_host: dev.jump_host.clone(),
            vpn: dev.vpn.clone(),
            legacy_ssh: Some(dev.legacy_ssh),
            label: Some("Primário anterior".into()),
        };
        let remaining = dev.fallback_access.clone();
        let mut updated = dev.with_endpoint(&chosen);
        updated.fallback_access = remaining;
        updated.add_fallback_endpoint(old_primary);
        let path = root.join("inventory.toml");
        zerith_tools::network::upsert_inventory_device(&path, updated)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Runs a parallel TCP + optional SNMPv2c snapshot across all devices of a client.
#[tauri::command]
pub async fn inventory_client_fleet_check(
    state: State<'_, AppState>,
    client: Option<String>,
) -> Result<ClientFleetCheck, String> {
    let root = state.root().to_path_buf();
    let cancel = zerith_providers::Cancel::default();
    tauri::async_runtime::spawn_blocking(move || {
        let started = Instant::now();
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let clients = zerith_tools::network::load_client_profiles(&here, Some(&root))?;
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        let want = client.as_deref().map(str::trim);
        let targets: Vec<_> = devices
            .into_iter()
            .filter(|d| match want {
                Some(w) => d
                    .client
                    .as_deref()
                    .is_some_and(|c| c.trim().eq_ignore_ascii_case(w)),
                None => d.client.is_none(),
            })
            .collect();

        let total = targets.len();
        let mut snapshots = Vec::with_capacity(total);
        for chunk in targets.chunks(6) {
            let mut batch: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|dev| {
                        let c_prof = dev.client.as_deref().and_then(|cn| {
                            clients
                                .iter()
                                .find(|p| p.name.trim().eq_ignore_ascii_case(cn.trim()))
                        });
                        let cancel_ref = &cancel;
                        scope.spawn(move || {
                            zerith_tools::network::collect_fleet_device_snapshot(
                                dev, c_prof, cancel_ref,
                            )
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            snapshots.append(&mut batch);
        }
        let online = snapshots.iter().filter(|s| s.reachable).count();
        Ok(ClientFleetCheck {
            client,
            total,
            online,
            elapsed_ms: started.elapsed().as_millis() as u64,
            snapshots,
        })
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
            let inferred_vendor =
                zerith_tools::network::infer_vendor_from_metadata(&alias, &user_val, None, &[])
                    .map_or("linux", |v| v.as_str())
                    .to_string();
            out.push(DeviceForm {
                name: alias,
                client: None,
                site: None,
                host: target_host,
                port: port_val,
                user: user_val.clone(),
                vendor: inferred_vendor,
                role: "server".into(),
                transport: "ssh".into(),
                jump_host: jump_val.clone(),
                legacy_ssh: false,
                fallback_access: Vec::new(),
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
            let entry = match by_key.get(&key) {
                Some(old) => zerith_tools::network::DeviceEntry {
                    secret_ref: old.secret_ref.clone().or(entry.secret_ref),
                    snmp_community_ref: old.snmp_community_ref.clone().or(entry.snmp_community_ref),
                    fallback_access: if entry.fallback_access.is_empty() {
                        old.fallback_access.clone()
                    } else {
                        entry.fallback_access
                    },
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

fn infer_zabbix_vendor(hay: &str) -> &'static str {
    let low = hay.to_ascii_lowercase();
    if low.contains("mikrotik") || low.contains("routeros") {
        "mikrotik_router_os"
    } else if low.contains("huawei")
        && (low.contains("olt") || low.contains("ma58") || low.contains("ma56"))
    {
        "huawei_olt"
    } else if low.contains("huawei") || low.contains("vrp") {
        "huawei_vrp"
    } else if low.contains("datacom") && low.contains("dmos") {
        "datacom_dmos"
    } else if low.contains("datacom") && low.contains("dmswitch") {
        "datacom_dmswitch"
    } else if low.contains("datacom") {
        "datacom"
    } else if low.contains("zte")
        || low.contains("c300")
        || low.contains("c320")
        || low.contains("c600")
    {
        "zte_olt"
    } else if low.contains("fiberhome") || low.contains("an55") || low.contains("an60") {
        "fiberhome_olt"
    } else if low.contains("parks") {
        "parks_olt"
    } else if low.contains("vsol") {
        "vsol_olt"
    } else if low.contains("ios xr") || low.contains("ios-xr") {
        "cisco_xr"
    } else if low.contains("nx-os") || low.contains("nxos") || low.contains("nexus") {
        "cisco_nxos"
    } else if low.contains("ios xe") || low.contains("ios-xe") {
        "cisco_iosxe"
    } else if low.contains("cisco") {
        "cisco_ios"
    } else if low.contains("juniper") || low.contains("junos") {
        "juniper_junos"
    } else if low.contains("fortinet") || low.contains("fortigate") || low.contains("fortios") {
        "fortinet_forti_os"
    } else if low.contains("vyos") || low.contains("edgeos") {
        "vyos"
    } else if low.contains("arista") {
        "arista_eos"
    } else if low.contains("proxmox") {
        "proxmox"
    } else if low.contains("unifi") {
        "ubiquiti_unifi"
    } else if low.contains("airos") || low.contains("ubiquiti") {
        "ubiquiti_airos"
    } else if low.contains("linux")
        || low.contains("ubuntu")
        || low.contains("debian")
        || low.contains("centos")
    {
        "linux"
    } else {
        "generic"
    }
}

fn infer_zabbix_role(hay: &str, vendor: &str) -> &'static str {
    let low = hay.to_ascii_lowercase();
    if low.contains("olt") || vendor.ends_with("_olt") {
        "olt"
    } else if low.contains("bng") || low.contains("pppoe") || low.contains("bras") {
        "bng"
    } else if low.contains("border") || low.contains("borda") || low.contains("bgp") {
        "border"
    } else if low.contains("core") {
        "core"
    } else if low.contains("firewall") || vendor == "fortinet_forti_os" {
        "firewall"
    } else if low.contains("switch") || vendor == "datacom_dmswitch" {
        "switch"
    } else if vendor == "proxmox" || vendor == "linux" {
        "server"
    } else {
        "core"
    }
}

/// Converts a Zabbix `host.get` JSON array into inventory [`DeviceForm`] candidates.
pub(crate) fn map_zabbix_hosts(
    raw: &serde_json::Value,
    group_filter: Option<&str>,
) -> Vec<DeviceForm> {
    let Some(arr) = raw.as_array() else {
        return Vec::new();
    };
    let gf = group_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let mut out = Vec::new();
    for h in arr {
        if h.get("status").and_then(|v| v.as_str()) == Some("1") {
            continue; // Disabled in Zabbix
        }
        let groups_arr = h
            .get("hostgroups")
            .or_else(|| h.get("groups"))
            .and_then(|v| v.as_array());
        let group_names: Vec<String> = groups_arr
            .map(|a| {
                a.iter()
                    .filter_map(|g| g.get("name").and_then(|v| v.as_str()).map(str::trim))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        if gf.as_ref().is_some_and(|want| {
            !group_names
                .iter()
                .any(|g| g.to_ascii_lowercase().contains(want))
        }) {
            continue;
        }

        let client = group_names
            .iter()
            .find(|g| {
                !matches!(
                    g.to_ascii_lowercase().as_str(),
                    "templates" | "discovered hosts" | "zabbix servers" | "virtual machines"
                )
            })
            .or_else(|| group_names.first())
            .cloned();

        let visible_name = h
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| h.get("host").and_then(|v| v.as_str()).map(str::trim))
            .unwrap_or("");
        if visible_name.is_empty() {
            continue;
        }

        let ifaces = h.get("interfaces").and_then(|v| v.as_array());
        let picked_iface = ifaces.and_then(|a| {
            a.iter()
                .find(|i| i.get("main").and_then(|m| m.as_str()) == Some("1"))
                .or_else(|| a.first())
        });
        let iface_addr = picked_iface
            .map(|i| {
                let use_ip = i.get("useip").and_then(|v| v.as_str()) != Some("0");
                let ip = i.get("ip").and_then(|v| v.as_str()).unwrap_or("").trim();
                let dns = i.get("dns").and_then(|v| v.as_str()).unwrap_or("").trim();
                if use_ip && !ip.is_empty() {
                    ip.to_string()
                } else if !dns.is_empty() {
                    dns.to_string()
                } else {
                    ip.to_string()
                }
            })
            .unwrap_or_default();
        let host_addr = if !iface_addr.is_empty() && iface_addr != "0.0.0.0" {
            iface_addr
        } else {
            h.get("host")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string()
        };
        if host_addr.is_empty() {
            continue;
        }

        let templates: Vec<&str> = h
            .get("parentTemplates")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let mut hay = String::new();
        hay.push_str(visible_name);
        hay.push(' ');
        hay.push_str(&templates.join(" "));
        if let Some(inv) = h.get("inventory").and_then(|v| v.as_object()) {
            for k in ["os", "os_short", "type", "vendor", "model"] {
                if let Some(val) = inv.get(k).and_then(|v| v.as_str()) {
                    hay.push(' ');
                    hay.push_str(val);
                }
            }
        }
        if let Some(tags) = h.get("tags").and_then(|v| v.as_array()) {
            for t in tags {
                if let Some(tk) = t.get("tag").and_then(|v| v.as_str()) {
                    hay.push(' ');
                    hay.push_str(tk);
                }
                if let Some(tv) = t.get("value").and_then(|v| v.as_str()) {
                    hay.push(' ');
                    hay.push_str(tv);
                }
            }
        }
        let vendor = infer_zabbix_vendor(&hay);
        let role = infer_zabbix_role(&hay, vendor);
        let desc = h
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.lines().next().unwrap_or(s).to_string());

        out.push(DeviceForm {
            name: visible_name.to_string(),
            client,
            site: None,
            host: host_addr,
            port: None,
            user: String::new(),
            vendor: vendor.into(),
            role: role.into(),
            transport: "ssh".into(),
            jump_host: None,
            legacy_ssh: false,
            fallback_access: Vec::new(),
            tags: vec!["zabbix".into()],
            description: desc,
            previous: None,
        });
    }
    out
}

/// Discovers Zabbix connection presets saved inside existing workflows.
#[tauri::command]
pub async fn inventory_zabbix_presets(
    state: State<'_, AppState>,
) -> Result<Vec<ZabbixPreset>, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let store = crate::workflows::open_store(&root)?;
        let wfs = store.list_workflows().map_err(|e| e.to_string())?;
        let mut presets = Vec::new();
        for wf in wfs {
            for node in wf.nodes {
                if node.kind != zerith_workflows::NodeKind::Zabbix {
                    continue;
                }
                let url = node
                    .config
                    .get("url")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if url.is_empty() {
                    continue;
                }
                let token_secret = node
                    .config
                    .get("token_secret")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let auth_mode = node
                    .config
                    .get("auth_mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("header")
                    .to_string();
                let insecure_tls = node
                    .config
                    .get("insecure_tls")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !presets
                    .iter()
                    .any(|p: &ZabbixPreset| p.url == url && p.token_secret == token_secret)
                {
                    presets.push(ZabbixPreset {
                        workflow_name: wf.name.clone(),
                        url,
                        token_secret,
                        auth_mode,
                        insecure_tls,
                    });
                }
            }
        }
        Ok(presets)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Fetches enabled hosts from Zabbix (`host.get`) and returns inventory candidates.
#[tauri::command]
pub async fn inventory_import_zabbix(
    url: String,
    token: Option<String>,
    token_secret: Option<String>,
    save_secret_name: Option<String>,
    auth_mode: Option<String>,
    insecure_tls: bool,
    group_filter: Option<String>,
) -> Result<Vec<DeviceForm>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let api_token = match token.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw_tok) => {
                if let Some(sec_name) = save_secret_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Configured
                        .set(sec_name, raw_tok)
                        .map_err(|e| format!("erro salvando token no cofre: {e}"))?;
                }
                raw_tok.to_string()
            }
            None => {
                let sec = token_secret
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "informe o token da API do Zabbix ou uma entrada do cofre".to_string()
                    })?;
                zerith_workflows::zabbix::vault_secret(sec).map_err(|e| e.to_string())?
            }
        };

        let mode = match auth_mode
            .as_deref()
            .unwrap_or("header")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "body" | "auth_field" => zerith_workflows::zabbix::AuthMode::Body,
            _ => zerith_workflows::zabbix::AuthMode::Header,
        };

        let client = zerith_workflows::zabbix::Client::new(
            &url,
            api_token,
            mode,
            std::time::Duration::from_secs(20),
            insecure_tls,
        )
        .map_err(|e| e.to_string())?;

        let params_v7 = serde_json::json!({
            "output": ["hostid", "host", "name", "status", "description"],
            "selectHostGroups": ["name"],
            "selectInterfaces": ["ip", "dns", "useip", "main", "type", "port"],
            "selectParentTemplates": ["name"],
            "selectTags": ["tag", "value"],
            "selectInventory": ["os", "os_short", "type", "vendor", "model"],
            "filter": { "status": "0" }
        });
        let raw = match client.call("host.get", params_v7) {
            Ok(v) => v,
            Err(_) => {
                let params_legacy = serde_json::json!({
                    "output": ["hostid", "host", "name", "status", "description"],
                    "selectGroups": ["name"],
                    "selectInterfaces": ["ip", "dns", "useip", "main", "type", "port"],
                    "selectParentTemplates": ["name"],
                    "selectTags": ["tag", "value"],
                    "selectInventory": ["os", "os_short", "type", "vendor", "model"],
                    "filter": { "status": "0" }
                });
                client
                    .call("host.get", params_legacy)
                    .map_err(|e| e.to_string())?
            }
        };
        Ok(map_zabbix_hosts(&raw, group_filter.as_deref()))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn find_zerith_cli_exe() -> Option<std::path::PathBuf> {
    let bin = if cfg!(windows) {
        "zerith.exe"
    } else {
        "zerith"
    };
    if let Some(p) = zerith_core::Paths::resolve()
        .bundled_tools()
        .map(|d| d.join(bin))
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
    {
        let direct = dir.join(bin);
        if direct.is_file() {
            return Some(direct);
        }
        let bundled = dir.join("bundled-tools").join(bin);
        if bundled.is_file() {
            return Some(bundled);
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(std::path::PathBuf::from);
    let extra = home
        .iter()
        .flat_map(|h| [h.join("bin"), h.join(".local").join("bin")]);
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain(extra)
        .map(|d| d.join(bin))
        .find(|p| p.is_file())
}

#[cfg(unix)]
fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// Launches an external interactive OS terminal window running `zerith connect`
/// (SSH, native Rust Telnet client, or Serial Console) for an inventory device.
#[tauri::command]
pub async fn inventory_open_terminal(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<String, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        let dev = zerith_tools::network::find_inventory_device(&devices, &name, client.as_deref())?;
        let title = format!("Zerith · {}", dev.display_qualified_name());
        let mut connect_args = vec![
            "connect".to_string(),
            "--pause-on-error".to_string(),
            "--name".to_string(),
            dev.name.clone(),
        ];
        if let Some(c) = dev
            .client
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            connect_args.push("--client".to_string());
            connect_args.push(c.to_string());
        }

        let cli = find_zerith_cli_exe().ok_or_else(|| {
            "binário `zerith` não encontrado em bundled-tools nem no PATH".to_string()
        })?;
        let cli_str = cli.to_string_lossy().into_owned();

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

            // Try Windows Terminal first (`wt new-tab`); avoid CREATE_NO_WINDOW so the
            // terminal GUI attaches cleanly.
            let mut wt = std::process::Command::new("wt.exe");
            wt.arg("new-tab")
                .arg("--title")
                .arg(&title)
                .arg("--")
                .arg(&cli_str)
                .args(&connect_args);
            if wt.spawn().is_ok() {
                return Ok(format!(
                    "Terminal aberto para {}",
                    dev.display_qualified_name()
                ));
            }

            // Bulletproof fallback: allocate a dedicated console directly for `zerith.exe`
            // without going through `cmd /C start` quoting quirks.
            let mut direct = std::process::Command::new(&cli);
            direct.args(&connect_args);
            direct.creation_flags(CREATE_NEW_CONSOLE);
            direct
                .spawn()
                .map_err(|e| format!("falha ao abrir terminal do Windows: {e}"))?;
            Ok(format!(
                "Terminal aberto para {}",
                dev.display_qualified_name()
            ))
        }

        #[cfg(target_os = "macos")]
        {
            let _ = &title;
            let mut joined = vec![sh_single_quote(&cli_str)];
            joined.extend(connect_args.iter().map(|a| sh_single_quote(a)));
            let full_cmd = joined.join(" ");
            let script = format!(
                "tell application \"Terminal\"\nactivate\ndo script \"{}\"\nend tell",
                full_cmd.replace('\\', "\\\\").replace('"', "\\\"")
            );
            std::process::Command::new("osascript")
                .args(["-e", &script])
                .spawn()
                .map_err(|e| format!("falha ao abrir Terminal.app: {e}"))?;
            Ok(format!(
                "Terminal aberto para {}",
                dev.display_qualified_name()
            ))
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let mut shell_parts = vec![sh_single_quote(&cli_str)];
            shell_parts.extend(connect_args.iter().map(|a| sh_single_quote(a)));
            let shell_line = format!(
                "{}; echo ''; echo '[Sessão encerrada. Pressione Enter para fechar]'; read _",
                shell_parts.join(" ")
            );
            let candidates: &[(&str, &[&str])] = &[
                ("x-terminal-emulator", &["-T"]),
                ("gnome-terminal", &["--title"]),
                ("konsole", &["-p"]),
                ("xfce4-terminal", &["--title"]),
                ("alacritty", &["--title"]),
                ("kitty", &["--title"]),
                ("xterm", &["-T"]),
            ];
            for (term, title_flag) in candidates {
                let mut cmd = std::process::Command::new(term);
                if *term == "gnome-terminal" {
                    cmd.args(*title_flag)
                        .arg(&title)
                        .args(["--", "sh", "-c", &shell_line]);
                } else if *term == "konsole" {
                    cmd.args(["--new-tab", "-e", "sh", "-c", &shell_line]);
                } else {
                    cmd.args(*title_flag)
                        .arg(&title)
                        .args(["-e", "sh", "-c", &shell_line]);
                }
                if cmd.spawn().is_ok() {
                    return Ok(format!(
                        "Terminal aberto para {}",
                        dev.display_qualified_name()
                    ));
                }
            }
            Err(format!(
                "nenhum emulador de terminal gráfico encontrado. Execute no seu terminal: {} {}",
                cli_str,
                connect_args.join(" ")
            ))
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NetEventRow {
    pub ts_ms: i64,
    pub kind: String,
    pub source: String,
    pub severity: String,
    pub summary: String,
    pub raw: String,
    pub alert: bool,
}

fn read_net_events(root: &Path, limit: usize, alerts_only: bool) -> Vec<NetEventRow> {
    let path = root.join("net_events.jsonl");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let cap = limit.clamp(1, 500);
    let mut rows = Vec::new();
    for line in raw.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<NetEventRow>(trimmed) else {
            continue;
        };
        if alerts_only && !ev.alert {
            continue;
        }
        rows.push(ev);
        if rows.len() >= cap {
            break;
        }
    }
    rows
}

#[tauri::command]
pub async fn inventory_net_events(
    state: State<'_, AppState>,
    limit: Option<usize>,
    alerts_only: Option<bool>,
) -> Result<Vec<NetEventRow>, String> {
    let root = state.root().to_path_buf();
    let lim = limit.unwrap_or(150);
    let only_alerts = alerts_only.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || Ok(read_net_events(&root, lim, only_alerts)))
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
        vault.set("acme_cisco", "s3cret-value").unwrap();
        let dev = |name: &str, client: Option<&str>, secret: Option<&str>| DeviceEntry {
            name: name.into(),
            client: client.map(Into::into),
            host: "10.0.0.1".into(),
            secret_ref: secret.map(Into::into),
            ..Default::default()
        };
        let groups = group(
            vec![
                dev("core-01", Some("Acme"), Some("acme_cisco")),
                dev("lab", None, None),
                dev("borda", Some("acme"), Some("missing")),
                dev("olt", Some("Globenet"), None),
            ],
            vec![zerith_tools::network::ClientProfile {
                name: "Globenet".into(),
                user: Some("noc".into()),
                secret_ref: Some("globenet_default".into()),
                snmp_community_ref: None,
                jump_host: None,
                vpn: None,
            }],
            &vault,
        );
        vault.set("globenet_default", "client-pass").unwrap();
        let names: Vec<_> = groups.iter().map(|g| g.client.clone()).collect();
        assert_eq!(names, [Some("Acme".into()), Some("Globenet".into()), None]);
        // borda and core-01, A-Z, under one Acme.
        let acme = &groups[0].devices;
        let order: Vec<_> = acme.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(order, ["borda", "core-01"]);
        assert_eq!(acme[0].secret_set, Some(false));
        assert_eq!(acme[1].secret_set, Some(true));
        assert!(!acme[1].secret_inherited);
        let json = serde_json::to_string(&groups).unwrap();
        assert!(!json.contains("s3cret-value"), "{json}");

        let groups2 = group(
            vec![dev("olt", Some("Globenet"), None)],
            vec![zerith_tools::network::ClientProfile {
                name: "Globenet".into(),
                user: Some("noc".into()),
                secret_ref: Some("globenet_default".into()),
                snmp_community_ref: None,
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
            dev("cisco-core", Some("AcmeNet"), Some("acme-cisco-core")),
            dev("cisco-core", Some("Outro"), Some("outro-cisco")),
            dev("lab", None, None),
        ];
        assert_eq!(
            device_secret_ref(&inv, Some("acmenet"), "cisco-core").unwrap(),
            "acme-cisco-core"
        );
        assert_eq!(
            device_secret_ref(&inv, Some("Outro"), "cisco-core").unwrap(),
            "outro-cisco"
        );
        assert!(device_secret_ref(&inv, None, "lab").is_err());
        assert!(device_secret_ref(&inv, Some("AcmeNet"), "anthropic").is_err());
    }

    fn form(name: &str, host: &str, user: &str) -> DeviceForm {
        DeviceForm {
            name: name.into(),
            client: Some("AcmeNet".into()),
            site: Some(" ".into()),
            host: host.into(),
            port: None,
            user: user.into(),
            vendor: "cisco_iosxe".into(),
            role: "core".into(),
            transport: "ssh".into(),
            jump_host: Some("198.18.10.1".into()),
            legacy_ssh: true,
            fallback_access: Vec::new(),
            tags: vec!["bng".into(), " ".into()],
            description: None,
            previous: None,
        }
    }

    #[test]
    fn the_device_form_becomes_a_checked_inventory_row() {
        let e = form_to_entry(form("cisco-core", "172.25.254.1", "netops"), None).unwrap();
        assert_eq!(e.port, 22);
        assert_eq!(e.site, None);
        assert_eq!(e.tags, ["bng"]);
        assert_eq!(e.jump_host.as_deref(), Some("198.18.10.1"));
        // A vault entry of its own when none is set.
        assert!(
            e.secret_ref.as_deref().is_some_and(|r| r.contains("cisco")),
            "{:?}",
            e.secret_ref
        );
        // An edit keeps the entry the device already had.
        let kept = form_to_entry(
            form("cisco-core", "172.25.254.1", "netops"),
            Some(&DeviceEntry {
                secret_ref: Some("acme-cisco-core".into()),
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(kept.secret_ref.as_deref(), Some("acme-cisco-core"));
        // Flag/shell injection in host or user, an unknown vendor, no name.
        assert!(form_to_entry(form("x", "-oProxyCommand=calc", "a"), None).is_err());
        assert!(form_to_entry(form("x", "10.0.0.1", "a;rm -rf"), None).is_err());
        let mut bad = form("x", "10.0.0.1", "a");
        bad.vendor = "nokia_magic".into();
        assert!(form_to_entry(bad, None).is_err());
        assert!(form_to_entry(form(" ", "10.0.0.1", "a"), None).is_err());
    }

    #[test]
    fn maps_zabbix_hosts_and_preserves_observed_state_separately_from_name() {
        let raw = serde_json::json!([
            {
                "hostid": "101",
                "host": "RB5009-REAL-SYS",
                "name": "Borda Principal Cliente X",
                "status": "0",
                "description": "Link BGP primario",
                "hostgroups": [{"name": "Templates"}, {"name": "ClienteX"}],
                "interfaces": [{"ip": "10.50.0.1", "dns": "", "useip": "1", "main": "1", "type": "2", "port": "161"}],
                "parentTemplates": [{"name": "MikroTik RouterOS by SNMP"}],
                "tags": [{"tag": "pop", "value": "centro"}],
                "inventory": {"os": "RouterOS 7.16", "vendor": "MikroTik"}
            },
            {
                "hostid": "102",
                "host": "huawei-olt-01",
                "name": "OLT Centro Huawei",
                "status": "0",
                "hostgroups": [{"name": "ClienteX"}],
                "interfaces": [{"ip": "10.50.0.10", "dns": "", "useip": "1", "main": "1"}],
                "parentTemplates": [{"name": "Huawei SmartAX MA5800"}],
                "tags": [],
                "inventory": {}
            },
            {
                "hostid": "103",
                "host": "disabled-box",
                "name": "Desabilitado",
                "status": "1",
                "hostgroups": [{"name": "ClienteX"}],
                "interfaces": [{"ip": "10.50.0.99", "useip": "1", "main": "1"}],
                "parentTemplates": [],
                "tags": [],
                "inventory": {}
            }
        ]);
        let mapped = map_zabbix_hosts(&raw, Some("clientex"));
        assert_eq!(mapped.len(), 2);
        assert_eq!(mapped[0].name, "Borda Principal Cliente X");
        assert_eq!(mapped[0].client.as_deref(), Some("ClienteX"));
        assert_eq!(mapped[0].host, "10.50.0.1");
        assert_eq!(mapped[0].vendor, "mikrotik_router_os");
        assert_eq!(mapped[1].name, "OLT Centro Huawei");
        assert_eq!(mapped[1].vendor, "huawei_olt");
        assert_eq!(mapped[1].role, "olt");

        let vault = Vault(Mutex::new(HashMap::new()));
        let mut states = BTreeMap::new();
        states.insert(
            "clientex::borda principal cliente x".into(),
            zerith_tools::network::DeviceObservedState {
                observed_hostname: Some("RB5009-REAL-SYS".into()),
                detected_os: Some("RouterOS 7.16".into()),
                last_reachable: Some(true),
                last_seen_at: Some(1_700_000_000),
                last_rtt_ms: Some(9),
                last_detail: Some("TCP 22 ok".into()),
            },
        );
        let dev = zerith_tools::network::DeviceEntry {
            name: "Borda Principal Cliente X".into(),
            client: Some("ClienteX".into()),
            host: "10.50.0.1".into(),
            vendor: zerith_tools::network::Vendor::MikrotikRouterOs,
            ..Default::default()
        };
        let tunnels = vec![zerith_tools::network::SystemTunnel {
            name: "wg-clientex".into(),
            address: Some("10.99.0.1".into()),
            routes: vec!["10.50.0.0/24".into()],
        }];
        let groups = group_with_state(vec![dev], vec![], &vault, &states, Some(&tunnels), &[]);
        assert_eq!(groups[0].devices[0].name, "Borda Principal Cliente X");
        assert_eq!(
            groups[0].devices[0].observed_hostname.as_deref(),
            Some("RB5009-REAL-SYS")
        );
        assert_eq!(groups[0].devices[0].last_reachable, Some(true));
        let vpn_st = groups[0].vpn_status.as_ref().unwrap();
        assert_eq!(vpn_st.state, "routed");
        assert_eq!(vpn_st.tunnel.as_deref(), Some("wg-clientex"));
    }

    #[test]
    fn build_backups_overview_matches_devices_and_unmatched_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let inv_toml = r#"
[[devices]]
client = "AcmeNet"
name = "cisco-core"
host = "192.0.2.1"
vendor = "cisco_iosxe"
role = "core"

[[devices]]
client = "GlobeNet"
name = "concentrador"
host = "192.0.2.2"
vendor = "mikrotik_router_os"
role = "bng"
"#;
        std::fs::write(root.join("inventory.toml"), inv_toml).unwrap();
        let facil_dir = root.join("backups").join("globenet").join("concentrador");
        std::fs::create_dir_all(&facil_dir).unwrap();
        std::fs::write(
            facil_dir.join("20261201-100000.cfg"),
            "/system identity\nset name=BNG\n",
        )
        .unwrap();
        std::fs::write(
            facil_dir.join("latest.cfg"),
            "/system identity\nset name=BNG\n",
        )
        .unwrap();

        let orphan_dir = root.join("backups").join("cliente_antigo").join("borda");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("latest.cfg"), "hostname BORDA-ANTIGA\n").unwrap();

        let ov = build_backups_overview(root).unwrap();
        assert_eq!(ov.total_devices, 2);
        assert_eq!(ov.backed_up_devices, 1);
        assert_eq!(ov.unmatched.len(), 1);
        assert_eq!(ov.unmatched[0].client_folder, "cliente_antigo");
        assert_eq!(ov.clients.len(), 2);
        let facil = ov
            .clients
            .iter()
            .find(|c| c.display_name == "GlobeNet")
            .unwrap();
        assert_eq!(facil.backed_up_devices, 1);
        assert_eq!(facil.devices[0].snapshot_count, 1);
        assert!(facil.devices[0].latest_path.is_some());
    }

    #[test]
    fn ssh_jump_probe_args_separates_port_and_supports_askpass() {
        let (args, jh, jp) =
            ssh_jump_probe_args("joao72991@45.232.64.142:9090", "10.68.68.2:22", None, true);
        assert_eq!(jh, "45.232.64.142");
        assert_eq!(jp, 9090);
        assert!(args.contains(&"NumberOfPasswordPrompts=1".to_string()));
        assert!(!args.contains(&"BatchMode=yes".to_string()));
        assert!(args.windows(2).any(|w| w == ["-p", "9090"]), "{args:?}");
        assert!(
            args.windows(3)
                .any(|w| w == ["-W", "10.68.68.2:22", "joao72991@45.232.64.142"]),
            "{args:?}"
        );

        let (alias_args, ah, ap) =
            ssh_jump_probe_args("amauri-borda-jump", "10.68.68.2:22", None, false);
        assert_eq!(ah, "amauri-borda-jump");
        assert_eq!(ap, 22);
        assert!(alias_args.contains(&"BatchMode=yes".to_string()));
        assert!(!alias_args.contains(&"-p".to_string()));
        assert!(alias_args
            .windows(3)
            .any(|w| w == ["-W", "10.68.68.2:22", "amauri-borda-jump"]));
    }

    #[test]
    fn read_net_events_reads_newest_first_filters_alerts_and_skips_bad_lines() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(read_net_events(tmp.path(), 50, false).is_empty());

        let lines = [
            serde_json::json!({
                "ts_ms": 1000,
                "kind": "syslog",
                "source": "10.0.0.1",
                "severity": "info",
                "summary": "Interface ge-0/0/1 up",
                "raw": "raw1",
                "alert": false
            })
            .to_string(),
            "not-valid-json".to_string(),
            serde_json::json!({
                "ts_ms": 2000,
                "kind": "snmp_trap",
                "source": "10.0.0.2",
                "severity": "crit",
                "summary": "BGP peer 198.51.100.1 down",
                "raw": "raw2",
                "alert": true
            })
            .to_string(),
        ];
        std::fs::write(tmp.path().join("net_events.jsonl"), lines.join("\n")).unwrap();

        let all = read_net_events(tmp.path(), 50, false);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].ts_ms, 2000);
        assert_eq!(all[1].ts_ms, 1000);

        let only_alerts = read_net_events(tmp.path(), 50, true);
        assert_eq!(only_alerts.len(), 1);
        assert_eq!(only_alerts[0].source, "10.0.0.2");
        assert!(only_alerts[0].alert);
    }
}
